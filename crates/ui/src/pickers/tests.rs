use super::*;
use cypher_proto::{FolderEntry, Model, ModelOption, ModelOptionChoice};

#[test]
fn runtime_install_errors_support_old_and_new_engines_without_hiding_other_errors() {
    for message in [
        "harness binary not found: Cypher runtime is not installed",
        "harness binary not found: Cypher Pi Runtime is not installed (/isolated/current/bin/pi)",
    ] {
        assert!(missing_pi_runtime(Some(HarnessId::Pi), message));
        assert!(!missing_pi_runtime(Some(HarnessId::Mock), message));
    }
    assert!(!missing_pi_runtime(
        Some(HarnessId::Pi),
        "Device is offline"
    ));
    assert!(!missing_pi_runtime(
        Some(HarnessId::Pi),
        "model discovery timed out"
    ));
    let remote = runtime_install_guidance("Training server", true);
    assert!(remote.contains("Training server"));
    assert!(remote.contains("Settings → Providers"));
    assert!(remote.contains("Download runtime"));
    assert!(remote.contains("will not install it on the remote device"));
    assert!(!runtime_install_guidance("My Mac", false).contains("remote device"));
    // Antigravity is a provider: the picker's "isn't ready" row points there
    // (its button opens Providers → Antigravity), not to Agents.
    assert!(super::render::AGY_NOT_READY.contains("Settings → Providers → Antigravity"));
    assert!(!super::render::AGY_NOT_READY.contains("Agents"));
}

#[gpui::test]
fn missing_runtime_button_keeps_the_chat_device_and_refresh_clears_errors(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::AppContext;
    use std::{cell::RefCell, rc::Rc};

    struct ErrorView(Entity<Pickers>);
    impl gpui::Render for ErrorView {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::of(cx).clone();
            div().w(px(500.0)).child(
                self.0
                    .update(cx, |pickers, cx| pickers.runtime_missing_row(&theme, cx)),
            )
        }
    }
    let pickers = cx.update(|cx| {
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        let state = cx.new(|_| {
            let mut state = AppState::new();
            state.local_device_id = Some("local-mac".into());
            state.selected_space = Some("remote-space".into());
            state.spaces.push(
                serde_json::from_value(serde_json::json!({
                    "id": "remote-space", "deviceId": "remote-linux", "path": "/repo",
                    "gitDetected": true, "createdAt": chrono::Utc::now(),
                }))
                .unwrap(),
            );
            state
        });
        cx.new(|cx| Pickers::new(state, cx))
    });
    let emitted = Rc::new(RefCell::new(None));
    let captured = emitted.clone();
    let _subscription = cx.update(|cx| {
        cx.subscribe(&pickers, move |_, event, _| {
            if let PickerEvent::OpenAgentSettings { target_device } = event {
                *captured.borrow_mut() = Some(target_device.clone());
            }
        })
    });
    let window = cx.open_window(gpui::size(px(600.0), px(400.0)), |_, _| {
        ErrorView(pickers.clone())
    });
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
    });
    let button = visual.debug_bounds("model-open-agents").unwrap();
    visual.simulate_click(button.center(), Default::default());
    assert_eq!(emitted.borrow().as_deref(), Some("remote-linux"));

    let generation = pickers.update(cx, |pickers, _| {
        pickers
            .models
            .insert(HarnessId::Pi, Loadable::Error("old install error".into()));
        pickers.harnesses = Loadable::Loading;
        pickers.model_generation
    });
    cx.update(bump_harness_catalog);
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(pickers.read(cx).models.is_empty());
        assert!(matches!(pickers.read(cx).harnesses, Loadable::Idle));
        assert_ne!(pickers.read(cx).model_generation, generation);
    });
}

#[gpui::test]
fn side_chat_picks_stamp_the_fork_row(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;

    // A side-chat fork: one synthetic selected row carrying the parent's
    // config. Model/traits picks must land on it (every send reads it).
    let (state, pickers) = cx.update(|cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new();
            state.local_device_id = Some("local-mac".into());
            state.chats.push(
                serde_json::from_value(serde_json::json!({
                    "id": "side-1", "deviceId": "local-mac", "archived": false,
                    "createdAt": chrono::Utc::now(),
                    "config": {
                        "harness": "pi", "model": "openai/gpt-5",
                        "reasoning": "high", "sandbox": "workspace-write",
                    },
                }))
                .unwrap(),
            );
            state.selected_chat = Some("side-1".into());
            state
        });
        let pickers = cx.new(|cx| {
            let mut pickers = Pickers::new(state.clone(), cx);
            pickers.set_side_chat();
            pickers
        });
        (state, pickers)
    });
    pickers.update(cx, |pickers, cx| {
        pickers.pick_model("claude-bridge/claude-opus-5".into(), cx);
        pickers.pick_reasoning(ReasoningLevel::Low, cx);
    });
    cx.update(|cx| {
        let config = state
            .read(cx)
            .selected_chat_row()
            .and_then(|c| c.config.clone())
            .unwrap();
        assert_eq!(config.harness, HarnessId::Pi);
        assert_eq!(config.model.as_deref(), Some("claude-bridge/claude-opus-5"));
        assert_eq!(config.reasoning, Some(ReasoningLevel::Low));
    });
}

fn bare_model(id: &str, label: &str) -> Model {
    Model {
        group_detail: None,
        id: id.into(),
        label: label.into(),
        description: None,
        reasoning_levels: Vec::new(),
        options: Vec::new(),
    }
}

#[test]
fn revalidation_keeps_usable_rows_and_only_reanchors_on_change() {
    let ready = Loadable::Ready(vec![bare_model("openai/gpt-5", "GPT-5")]);
    let grown = Loadable::Ready(vec![
        bare_model("openai/gpt-5", "GPT-5"),
        bare_model("claude-bridge/claude-opus-5", "Claude Opus 5"),
    ]);
    let error = Loadable::Error("relay down".into());
    // A failed refresh must not replace rows the user can still pick.
    assert!(Pickers::keeps_current_rows(Some(&ready), &error));
    // A first load surfaces its error row; a fresh catalog always lands.
    assert!(!Pickers::keeps_current_rows(
        Some(&Loadable::Loading),
        &error
    ));
    assert!(!Pickers::keeps_current_rows(None, &error));
    assert!(!Pickers::keeps_current_rows(Some(&ready), &grown));
    // Same rows confirmed: leave the keyboard highlight where it is.
    assert!(!Pickers::rows_changed(Some(&ready), Some(&ready)));
    // New rows (a host that bundled pi-claude-bridge) or a first load re-anchor.
    assert!(Pickers::rows_changed(Some(&ready), Some(&grown)));
    assert!(Pickers::rows_changed(
        Some(&Loadable::Loading),
        Some(&ready)
    ));
    assert!(Pickers::rows_changed(None, Some(&ready)));
}

#[test]
fn normalize_drops_default_alias_and_folds_orphan_1m_rows() {
    // The shape an OLDER engine serves: a `default` alias row plus
    // 1M-pinned variants with no bare base. Wire labels are kept.
    let models = normalize_model_rows(vec![
        bare_model("default", "Default (recommended)"),
        bare_model("titan[1m]", "Titan (1M context)"),
        bare_model("gpt-x-9[1m]", "GPT X-9"),
        bare_model("nano", "Nano"),
    ]);
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["titan", "gpt-x-9", "nano"]
    );
    assert_eq!(models[0].label, "Titan");
    assert_eq!(models[1].label, "GPT X-9");
    // Folded rows pin the Context Window trait to 1M.
    assert!(
        models[0]
            .options
            .iter()
            .any(|o| o.id == "contextWindow" && o.default_choice == "1m")
    );
    assert!(models[2].options.is_empty());

    // A `default`-only list survives (nothing real to prefer).
    let only_default = normalize_model_rows(vec![bare_model("default", "Default")]);
    assert_eq!(only_default.len(), 1);

    // A base-plus-variant pair (already folded by a NEWER engine — the
    // variant never reaches us; belt-and-braces if it does): variant
    // drops, base is untouched.
    let paired = normalize_model_rows(vec![
        bare_model("titan-5", "Titan 5"),
        bare_model("titan-5[1m]", "Titan 5 (1M)"),
    ]);
    assert_eq!(paired.len(), 1);
    assert_eq!(paired[0].id, "titan-5");

    // Idempotent over a clean list.
    let clean = vec![bare_model("titan-5", "Titan 5")];
    assert_eq!(normalize_model_rows(clean.clone()), clean);
}

#[test]
fn traits_summary_formats_non_defaults() {
    let model = Model {
        group_detail: None,
        id: "opus".into(),
        label: "Opus".into(),
        description: None,
        reasoning_levels: vec![ReasoningLevel::Medium, ReasoningLevel::High],
        options: vec![
            ModelOption {
                id: "context".into(),
                label: "Context window".into(),
                choices: vec![
                    ModelOptionChoice {
                        id: "standard".into(),
                        label: "Standard".into(),
                    },
                    ModelOptionChoice {
                        id: "1m".into(),
                        label: "1M".into(),
                    },
                ],
                default_choice: "standard".into(),
            },
            ModelOption {
                id: "speed".into(),
                label: "Speed".into(),
                choices: vec![
                    ModelOptionChoice {
                        id: "normal".into(),
                        label: "Normal".into(),
                    },
                    ModelOptionChoice {
                        id: "fast".into(),
                        label: "Fast".into(),
                    },
                ],
                default_choice: "normal".into(),
            },
        ],
    };
    let mut selections = serde_json::Map::new();
    selections.insert("context".into(), serde_json::Value::String("1m".into()));
    selections.insert("speed".into(), serde_json::Value::String("fast".into()));
    assert_eq!(
        traits_summary(Some(&model), Some(ReasoningLevel::High), &selections),
        Some("High · 1M · Fast".to_string())
    );
    assert_eq!(
        model_chip_traits_suffix(Some(&model), Some(ReasoningLevel::High), &selections),
        Some("High · 1M · Fast".to_string())
    );
    // All defaults: model chip suffix stays concise (reasoning only, no "Standard · Normal" noise).
    assert_eq!(
        model_chip_traits_suffix(
            Some(&model),
            Some(ReasoningLevel::High),
            &serde_json::Map::new()
        ),
        Some("High".to_string())
    );
    assert_eq!(
        model_chip_traits_suffix(Some(&model), None, &serde_json::Map::new()),
        None
    );
    // All defaults: the effective choices still read on the trigger.
    assert_eq!(
        traits_summary(Some(&model), None, &serde_json::Map::new()),
        Some("Standard · Normal".to_string())
    );
    // A saved choice the option no longer offers falls back to the default
    // label rather than vanishing or echoing a stale id.
    let mut stale = serde_json::Map::new();
    stale.insert(
        "speed".into(),
        serde_json::Value::String("ludicrous".into()),
    );
    assert_eq!(
        traits_summary(Some(&model), None, &stale),
        Some("Standard · Normal".to_string())
    );
    // Reasoning shows without a model too.
    assert_eq!(
        traits_summary(
            None,
            Some(ReasoningLevel::Ultrathink),
            &serde_json::Map::new()
        ),
        Some("Ultrathink".to_string())
    );
    // Nothing to describe → "Traits" fallback upstream.
    assert_eq!(traits_summary(None, None, &serde_json::Map::new()), None);

    // Customized (bright trigger) only when something departs from its
    // default: default-choice selections and the default reasoning level
    // don't count; stale ids don't either.
    let ladder = model.reasoning_levels.clone();
    assert!(traits_customized(
        Some(&model),
        Some(ReasoningLevel::High),
        &ladder,
        &selections
    ));
    assert!(!traits_customized(
        Some(&model),
        default_reasoning(&ladder),
        &ladder,
        &serde_json::Map::new()
    ));
    let mut defaults = serde_json::Map::new();
    defaults.insert("speed".into(), serde_json::Value::String("normal".into()));
    assert!(!traits_customized(
        Some(&model),
        default_reasoning(&ladder),
        &ladder,
        &defaults
    ));
    assert!(!traits_customized(
        Some(&model),
        default_reasoning(&ladder),
        &ladder,
        &stale
    ));
    assert!(traits_customized(
        Some(&model),
        Some(ReasoningLevel::Medium),
        &ladder,
        &serde_json::Map::new()
    ));
}

#[test]
fn folder_paths_and_breadcrumbs() {
    assert_eq!(parent_path("/home/w/dev"), Some("/home/w".to_string()));
    assert_eq!(parent_path("/home"), Some("/".to_string()));
    assert_eq!(parent_path("/home/"), Some("/".to_string()));
    assert_eq!(parent_path("/"), None);
    assert_eq!(parent_path(""), None);
    assert_eq!(child_path("/home", "w"), "/home/w");
    assert_eq!(child_path("/", "home"), "/home");
    let crumbs = breadcrumbs("/home/w/dev");
    let labels: Vec<&str> = crumbs.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, ["/", "home", "w", "dev"]);
    assert_eq!(crumbs[2].1, "/home/w");
    assert_eq!(breadcrumbs("/").len(), 1);
}

#[test]
fn completion_prefix_lengths() {
    // Case-insensitive; the length indexes into the NAME's bytes.
    assert_eq!(completion_prefix_len("Documents", "doc"), Some(3));
    assert_eq!(&"Documents"[3..], "uments");
    assert_eq!(completion_prefix_len("cypher", "cypher"), Some(6));
    assert_eq!(completion_prefix_len("cypher", ""), Some(0));
    assert_eq!(completion_prefix_len("cypher", "dev"), None);
    // Longer than the name → not a prefix.
    assert_eq!(completion_prefix_len("dev", "devel"), None);
    // Multibyte names slice on a char boundary.
    assert_eq!(completion_prefix_len("héllo", "hé"), Some(3));
    assert_eq!(&"héllo"[3..], "llo");
}

#[test]
fn segment_target_resolution() {
    let names = ["github", "GitHub", "worktree"];
    // Exact casing beats the earlier case-insensitive sibling…
    assert_eq!(segment_target(&names, "GitHub"), Some(1));
    assert_eq!(segment_target(&names, "github"), Some(0));
    // …but with no exact-cased hit, case-insensitive exact still lands.
    assert_eq!(segment_target(&names, "WORKTREE"), Some(2));
    // Unique prefix descends; an ambiguous one keeps the slash honest.
    assert_eq!(segment_target(&names, "work"), Some(2));
    assert_eq!(segment_target(&names, "g"), None);
    assert_eq!(segment_target(&names, "x"), None);
}

#[test]
fn browser_navigation_reducer() {
    let listing = FolderListing {
        path: "/home/w".into(),
        entries: vec![
            FolderEntry {
                name: "notes.txt".into(),
                is_dir: false,
                is_repo: false,
            },
            FolderEntry {
                name: "dev".into(),
                is_dir: true,
                is_repo: false,
            },
            FolderEntry {
                name: "cypher".into(),
                is_dir: true,
                is_repo: true,
            },
        ],
        truncated: false,
    };
    // Files never show as rows.
    assert_eq!(browser_rows(&listing).len(), 2);
    assert_eq!(browser_rows(&listing)[1].name, "cypher");
}

#[test]
fn resolved_chat_config_requires_harness() {
    let mut resolved = ResolvedRunConfig::default();
    assert!(resolved.chat_config().is_none());
    resolved.harness = Some(HarnessId::Mock);
    resolved.model = Some("opus".into());
    resolved.reasoning = Some(ReasoningLevel::High);
    let config = resolved.chat_config().expect("harness set");
    assert_eq!(config.harness, HarnessId::Mock);
    assert_eq!(config.model.as_deref(), Some("opus"));
    assert_eq!(config.sandbox, SandboxLevel::WorkspaceWrite);
    // A draft's permission pick rides the new chat's config and its run.
    resolved.sandbox = Some(SandboxLevel::ReadOnly);
    assert_eq!(
        resolved.chat_config().unwrap().sandbox,
        SandboxLevel::ReadOnly
    );
    assert_eq!(resolved.sandbox_level(), SandboxLevel::ReadOnly);
}

#[test]
fn permission_levels_are_labeled_strictest_first() {
    assert_eq!(
        PERMISSION_LEVELS.map(|entry| entry.level),
        [
            SandboxLevel::ReadOnly,
            SandboxLevel::WorkspaceWrite,
            SandboxLevel::DangerFullAccess
        ]
    );
    assert_eq!(
        PERMISSION_LEVELS.map(|entry| entry.value),
        ["ask", "project", "full"]
    );
    assert_eq!(
        permission_level(SandboxLevel::WorkspaceWrite).label,
        "Edit project"
    );
    assert_eq!(
        permission_level(SandboxLevel::ReadOnly).label,
        "Ask before edits"
    );
    assert_eq!(
        permission_level(SandboxLevel::DangerFullAccess).label,
        "Full access"
    );
}

#[test]
fn default_model_is_first_catalog_row() {
    let models = vec![
        Model {
            group_detail: None,
            id: "flagship".into(),
            label: "Flagship".into(),
            description: None,
            reasoning_levels: vec![],
            options: vec![],
        },
        Model {
            group_detail: None,
            id: "fast".into(),
            label: "Fast".into(),
            description: None,
            reasoning_levels: vec![],
            options: vec![],
        },
    ];
    assert_eq!(default_model(&models).map(|m| &*m.id), Some("flagship"));
    assert!(default_model(&[]).is_none());
}

#[test]
fn default_reasoning_prefers_high_then_medium() {
    use ReasoningLevel::*;
    // Recommended default is High (user-corrected), even on full ladders.
    assert_eq!(
        default_reasoning(&[Low, Medium, High, XHigh, Max, Ultracode, Ultrathink]),
        Some(High)
    );
    assert_eq!(default_reasoning(&[Low, Medium, High, Max]), Some(High));
    // No High: Medium.
    assert_eq!(default_reasoning(&[Minimal, Low, Medium]), Some(Medium));
    // Neither offered: first entry.
    assert_eq!(default_reasoning(&[Minimal, Low]), Some(Minimal));
    // Ladder-less model (Haiku): no reasoning at all.
    assert_eq!(default_reasoning(&[]), None);
}

#[test]
fn clamp_reasoning_keeps_offered_levels_and_heals_foreign_ones() {
    use ReasoningLevel::*;
    let ladder = [Low, Medium, High, Max];
    // A pick the ladder offers survives.
    assert_eq!(clamp_reasoning(Some(Max), &ladder), Some(Max));
    // A remembered level the new model doesn't offer heals to its default.
    assert_eq!(clamp_reasoning(Some(XHigh), &ladder), Some(High));
    // No pick at all resolves to the concrete default too.
    assert_eq!(clamp_reasoning(None, &ladder), Some(High));
    assert_eq!(clamp_reasoning(Some(High), &[]), None);
}

#[test]
fn mock_harness_hidden_unless_alone() {
    let descriptor = |id: HarnessId, name: &str| HarnessDescriptor {
        id,
        name: name.into(),
        supports_steering: true,
        steering_mode: cypher_proto::SteeringMode::StepBoundary,
        reasoning_levels: vec![],
        installed: true,
        enabled: None,
    };
    let mixed = vec![
        descriptor(HarnessId::Mock, "Mock"),
        descriptor(HarnessId::ClaudeCode, "Claude Code"),
        descriptor(HarnessId::Pi, "Pi"),
    ];
    // Production exposes only Pi…
    let visible = visible_harnesses_impl(&mixed, false);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, HarnessId::Pi);
    let only_mock = vec![descriptor(HarnessId::Mock, "Mock")];
    assert_eq!(visible_harnesses_impl(&only_mock, false).len(), 0);
    // …and opted back in by CYPHER_HARNESS=mock (the e2e rig), alongside Pi.
    assert_eq!(visible_harnesses_impl(&mixed, true).len(), 2);
    assert_eq!(visible_harnesses_impl(&mixed, true)[0].id, HarnessId::Mock);
    assert_eq!(visible_harnesses_impl(&mixed, true)[1].id, HarnessId::Pi);
}

#[test]
fn model_provider_id_uses_pi_prefix_and_mock_sentinel() {
    assert_eq!(
        model_provider_id(HarnessId::Pi, "anthropic/claude-sonnet-4"),
        "anthropic"
    );
    assert_eq!(
        model_provider_id(HarnessId::Pi, "openai-codex/gpt-5"),
        "openai-codex"
    );
    assert_eq!(model_provider_id(HarnessId::Pi, "mvp-lab/kimi"), "mvp-lab");
    assert_eq!(model_provider_id(HarnessId::Pi, "unknown/x"), "other");
    assert_eq!(model_provider_id(HarnessId::Mock, "any"), "mock");
    assert_eq!(provider_display_name("anthropic").as_ref(), "Claude");
    assert_eq!(provider_display_name("openai-codex").as_ref(), "ChatGPT");
    assert_eq!(provider_display_name("mvp-lab").as_ref(), "mvp-lab");
}

#[test]
fn offered_harnesses_follow_the_catalog_enabled_flags() {
    let descriptor = |id: HarnessId, name: &str, enabled: Option<bool>| HarnessDescriptor {
        id,
        name: name.into(),
        supports_steering: true,
        steering_mode: cypher_proto::SteeringMode::StepBoundary,
        reasoning_levels: vec![],
        installed: true,
        enabled,
    };
    let catalog = |claude: Option<bool>, codex: Option<bool>, grok: Option<bool>| {
        vec![
            descriptor(HarnessId::Mock, "Mock", Some(false)),
            descriptor(HarnessId::ClaudeCode, "Claude Code", claude),
            descriptor(HarnessId::Codex, "Codex", codex),
            descriptor(HarnessId::Grok, "Grok", grok),
        ]
    };
    // Unsupported harnesses remain hidden even when the catalog predates
    // the enabled flag.
    let offered = offered_harnesses_impl(&catalog(None, None, None), false);
    assert!(offered.is_empty());
    // Non-Pi enablement flags cannot make unsupported harnesses visible.
    let offered = offered_harnesses_impl(&catalog(Some(true), Some(false), Some(true)), false);
    assert!(offered.is_empty());
    // The dev-rig mock opt-in survives the supported-harness filter.
    let offered = offered_harnesses_impl(&catalog(Some(true), Some(false), None), true);
    assert_eq!(
        offered.iter().map(|d| d.id).collect::<Vec<_>>(),
        vec![HarnessId::Mock]
    );
    let pi = descriptor(HarnessId::Pi, "Pi", Some(true));
    assert_eq!(
        offered_harnesses_impl(&[pi], false)
            .iter()
            .map(|d| d.id)
            .collect::<Vec<_>>(),
        vec![HarnessId::Pi]
    );
}

#[test]
fn resolve_checkout_plan_pin_is_authoritative_only_for_its_space_on_canvas() {
    let pin = PinnedCheckout {
        space: "s1".into(),
        plan: CheckoutPlan::ReuseWorktree {
            path: "/repo/.worktrees/wt".into(),
            branch: None,
        },
    };
    let derived = CheckoutPlan::CurrentCheckout {
        branch: Some("main".into()),
    };

    // Same space, on the canvas → the pin wins (authoritative without refs).
    assert_eq!(
        Pickers::resolve_checkout_plan(Some(&pin), Some("s1"), true, derived.clone()),
        CheckoutPlan::ReuseWorktree {
            path: "/repo/.worktrees/wt".into(),
            branch: None,
        }
    );
    // A different selected space → the pin never leaks onto it.
    assert_eq!(
        Pickers::resolve_checkout_plan(Some(&pin), Some("s2"), true, derived.clone()),
        derived.clone()
    );
    // Inside a session (not the canvas) → the pin does not apply.
    assert_eq!(
        Pickers::resolve_checkout_plan(Some(&pin), Some("s1"), false, derived.clone()),
        derived.clone()
    );
    // No live row — a "no project" canvas or a dangling space id — → the
    // pin never applies, even though the raw selection id might match.
    assert_eq!(
        Pickers::resolve_checkout_plan(Some(&pin), None, true, derived.clone()),
        derived.clone()
    );
    // No pin → the derived refs-based plan.
    assert_eq!(
        Pickers::resolve_checkout_plan(None, Some("s1"), true, derived.clone()),
        derived.clone()
    );

    // A current-checkout pin (the project plus) resets to branch-less.
    let project_pin = PinnedCheckout {
        space: "s1".into(),
        plan: CheckoutPlan::CurrentCheckout { branch: None },
    };
    assert_eq!(
        Pickers::resolve_checkout_plan(Some(&project_pin), Some("s1"), true, derived.clone()),
        CheckoutPlan::CurrentCheckout { branch: None }
    );
}

#[test]
fn owner_transition_required_is_an_exact_stamp_match() {
    // `target_checkout` synchronizes the owner stamps BEFORE setting the
    // fresh pin; the deferred state observer then re-runs the same rule and
    // must be a no-op (matching stamps → no reset, so the pin survives).
    let some_a = Some("a".to_string());
    let some_b = Some("b".to_string());
    // A real change → transition (the observer would clear a stale pin).
    assert!(Pickers::owner_transition_required(&some_a, &some_b));
    assert!(Pickers::owner_transition_required(&some_a, &None));
    assert!(Pickers::owner_transition_required(&None, &some_b));
    // Matching stamps (what a post-`target_checkout` observer sees) → no-op.
    assert!(!Pickers::owner_transition_required(&some_a, &some_a));
    assert!(!Pickers::owner_transition_required(&None, &None));
}

#[test]
fn no_project_invalidates_pin_not_mere_mask() {
    // The opt-out must CLEAR the pin even though the raw selected-space id
    // is left in place — masking alone (via `pinned_plan`) would let a
    // later re-pick of the same project revive a stale pin.
    assert!(Pickers::no_project_invalidates_pin(true, true));
    // No pin, or no opt-out → nothing to invalidate.
    assert!(!Pickers::no_project_invalidates_pin(false, true));
    assert!(!Pickers::no_project_invalidates_pin(true, false));
    assert!(!Pickers::no_project_invalidates_pin(false, false));
}

#[test]
fn clear_pinned_target_drops_pin_and_its_mirror_only_when_pinned() {
    // A worktree pin mirrors `config.branch` + `config.checkout = Local`
    // (see `target_checkout`); clearing must drop BOTH, else the
    // refs-derived plan reconstructs the same worktree from config+refs
    // after a global New Session or a no-project/reselect.
    let make_pin = || PinnedCheckout {
        space: "s1".into(),
        plan: CheckoutPlan::ReuseWorktree {
            path: "/repo/.worktrees/wt".into(),
            branch: Some("feature".into()),
        },
    };
    // Pinned ReuseWorktree mirror: pin + mirrored branch/checkout clear.
    let mut pinned = Some(make_pin());
    let mut branch = Some("feature".to_string());
    let mut checkout = CheckoutKind::Local;
    Pickers::clear_pinned_target_impl(&mut pinned, &mut branch, &mut checkout);
    assert!(pinned.is_none());
    assert_eq!(branch, None);
    assert_eq!(checkout, CheckoutKind::default());
    // A NewWorktree mirror resets to the default (Local) kind too.
    let mut pinned = Some(make_pin());
    let mut branch = Some("main".to_string());
    let mut checkout = CheckoutKind::NewWorktree;
    Pickers::clear_pinned_target_impl(&mut pinned, &mut branch, &mut checkout);
    assert!(pinned.is_none());
    assert_eq!(branch, None);
    assert_eq!(checkout, CheckoutKind::default());
    // Unpinned: an ordinary/manual draft is preserved untouched.
    let mut pinned = None;
    let mut branch = Some("topic".to_string());
    let mut checkout = CheckoutKind::NewWorktree;
    Pickers::clear_pinned_target_impl(&mut pinned, &mut branch, &mut checkout);
    assert!(pinned.is_none());
    assert_eq!(branch.as_deref(), Some("topic"));
    assert_eq!(checkout, CheckoutKind::NewWorktree);
}

#[test]
fn ref_label_impl_pinned_current_and_reuse_read_bare_branch() {
    // Pinned Current/Reuse display mode: the plan is authoritative over any
    // stale draft `config.checkout` — a same-project hover-add onto a
    // worktree must read as its branch name, never "From …".
    assert_eq!(
        Pickers::ref_label_impl(false, Some("main")),
        SharedString::from("main")
    );
    assert_eq!(
        Pickers::ref_label_impl(false, Some("topic")),
        SharedString::from("topic")
    );
    // A pinned NewWorktree keeps the "From <base>" form.
    assert_eq!(
        Pickers::ref_label_impl(true, Some("main")),
        SharedString::from("From main")
    );
    // Unknown branch (detached worktree / refs never loaded) → placeholder.
    assert_eq!(
        Pickers::ref_label_impl(false, None),
        SharedString::from("Select ref")
    );
    assert_eq!(
        Pickers::ref_label_impl(true, None),
        SharedString::from("Select ref")
    );
}

#[test]
fn checkout_kind_icon_pinned_current_reads_bare_folder() {
    // Pinned "Current checkout" → bare folder (even behind a stale
    // NewWorktree draft); worktree-backed and fresh-worktree targets →
    // folder-with-files.
    assert_eq!(Pickers::checkout_kind_icon(true), crate::kit::icons::FOLDER);
    assert_eq!(
        Pickers::checkout_kind_icon(false),
        crate::kit::icons::FOLDER_WITH_FILES
    );
}

/// `protocol/vectors/native-claude-models-v1.json` (the iOS twin is
/// `NativeClaudeModelsTests`): a `claude-code` chat's picker offers the Pi
/// catalog's Claude-subscription rows under their Claude Code ids, grouped
/// as "Claude subscription", and its chips show its Pi twin's name and
/// effort.
#[gpui::test]
fn native_claude_model_vectors(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;

    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/native-claude-models-v1.json"
    ))
    .unwrap();
    let pi_models: Vec<Model> = serde_json::from_value(vectors["piModels"].clone()).unwrap();
    for (provider, name) in vectors["providerNames"].as_object().unwrap() {
        assert_eq!(provider_display_name(provider).as_ref(), name, "{provider}");
    }
    cx.update(crate::widgets::text_input::init);
    let cases = vectors["cases"].as_array().unwrap();
    assert!(cases.len() >= 6);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let chat = &case["chat"];
        let expect = &case["expect"];
        let pickers = cx.update(|cx| {
            let state = cx.new(|_| {
                let mut state = AppState::new();
                state.local_device_id = Some("local-mac".into());
                let mut row = serde_json::json!({
                    "id": "chat-1", "deviceId": "local-mac", "archived": false,
                    "createdAt": chrono::Utc::now(),
                    "config": {
                        "harness": chat["harness"], "model": chat["model"],
                        "reasoning": chat["reasoning"], "sandbox": "workspace-write",
                    },
                });
                if let Some(runtime) = chat.get("runtime") {
                    row["runtime"] = runtime.clone();
                }
                state.chats.push(serde_json::from_value(row).unwrap());
                state.selected_chat = Some("chat-1".into());
                state
            });
            cx.new(|cx| Pickers::new(state, cx))
        });
        pickers.update(cx, |pickers, cx| {
            pickers.harnesses = Loadable::Ready(vec![HarnessDescriptor {
                id: HarnessId::Pi,
                name: "Pi".into(),
                supports_steering: true,
                steering_mode: cypher_proto::SteeringMode::StepBoundary,
                reasoning_levels: Vec::new(),
                installed: true,
                enabled: Some(true),
            }]);
            pickers.store_models(HarnessId::Pi, Loadable::Ready(pi_models.clone()));
            let harness = pickers.effective_harness(cx).unwrap();
            let id = pickers.effective_model_id(cx).unwrap().to_string();
            let label = pickers
                .selected_model(cx)
                .map(|m| m.label.clone())
                .unwrap_or(id.clone());
            assert_eq!(label, expect["label"].as_str().unwrap(), "{name}: label");
            assert_eq!(
                model_provider_id(harness, &id),
                expect["provider"].as_str().unwrap(),
                "{name}: provider"
            );
            let ladder: Vec<ReasoningLevel> =
                serde_json::from_value(expect["reasoningLevels"].clone()).unwrap();
            assert_eq!(pickers.trait_ladder(cx), ladder, "{name}: ladder");
            let effort: Option<ReasoningLevel> =
                serde_json::from_value(expect["effort"].clone()).unwrap();
            let shown = (!pickers.trait_ladder(cx).is_empty())
                .then(|| pickers.effective_reasoning(cx))
                .flatten();
            assert_eq!(shown, effort, "{name}: effort chip");
            if let Some(offered) = expect.get("offered") {
                // The plain list opens on the chat's own group, headed by
                // its name.
                let heading =
                    model_list_heading(false, false, pickers.viewed_provider(cx).as_deref(), None);
                assert_eq!(
                    heading.as_deref(),
                    vectors["providerNames"][expect["provider"].as_str().unwrap()].as_str(),
                    "{name}: heading"
                );
                let groups: Vec<String> = serde_json::from_value(expect["groups"].clone()).unwrap();
                assert_eq!(pickers.provider_tabs(cx), groups, "{name}: groups");
                // Every group's rows, as a pick of each writes the row.
                let mut rows = Vec::new();
                for group in &groups {
                    pickers.selected_provider = Some(group.clone());
                    rows.extend(pickers.visible_model_rows(cx).into_iter().map(
                        |row| serde_json::json!({ "harness": row.harness, "model": row.model.id }),
                    ));
                }
                pickers.selected_provider = None;
                assert_eq!(&serde_json::Value::Array(rows), offered, "{name}: offered");
            }
        });
    }
}

/// `native-claude-models-v1.json` `picks`: what a pick of each catalog row
/// writes to a committed chat (the iOS twin is `HarnessCatalog.configPick`).
#[test]
fn chat_pick_vectors() {
    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/native-claude-models-v1.json"
    ))
    .unwrap();
    let cases = vectors["picks"]["cases"].as_array().unwrap();
    assert!(cases.len() >= 5);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let chat: HarnessId = serde_json::from_value(case["chat"].clone()).unwrap();
        let (harness, model) = chat_pick(chat, HarnessId::Pi, case["row"].as_str().unwrap());
        assert_eq!(
            serde_json::json!({ "harness": harness, "model": model }),
            case["writes"],
            "{name}"
        );
    }
}

/// A native chat's picker offers a Pi model; picking it writes the chat's
/// row as a Pi chat's, so its next send hands it off (runtimes.md §8).
#[gpui::test]
fn a_native_chat_picks_a_pi_model_from_its_picker(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;

    cx.update(crate::widgets::text_input::init);
    let (state, pickers) = cx.update(|cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new();
            state.local_device_id = Some("local-mac".into());
            state.chats.push(
                serde_json::from_value(serde_json::json!({
                    "id": "native-1", "deviceId": "local-mac", "archived": false,
                    "createdAt": chrono::Utc::now(), "runtime": "claude-sdk",
                    "config": {
                        "harness": "claude-code", "model": "claude-opus-5-5",
                        "reasoning": "high", "sandbox": "workspace-write",
                    },
                }))
                .unwrap(),
            );
            state.selected_chat = Some("native-1".into());
            state
        });
        let pickers = cx.new(|cx| {
            let mut pickers = Pickers::new(state.clone(), cx);
            pickers.set_side_chat();
            pickers
        });
        (state, pickers)
    });
    pickers.update(cx, |pickers, cx| {
        pickers.harnesses = Loadable::Ready(vec![HarnessDescriptor {
            id: HarnessId::Pi,
            name: "Pi".into(),
            supports_steering: true,
            steering_mode: cypher_proto::SteeringMode::StepBoundary,
            reasoning_levels: Vec::new(),
            installed: true,
            enabled: Some(true),
        }]);
        pickers.store_models(
            HarnessId::Pi,
            Loadable::Ready(vec![
                bare_model("openai/gpt-5", "GPT-5"),
                bare_model("claude-bridge/claude-opus-5-5", "Claude Opus 5.5"),
            ]),
        );
        assert_eq!(pickers.provider_tabs(cx), vec!["openai", "claude-bridge"]);
        // It opens on its own group; the other group is a tab away.
        assert_eq!(
            pickers.viewed_provider(cx).as_deref(),
            Some("claude-bridge")
        );
        pickers.pick_provider("openai".into(), cx);
        let rows = pickers.visible_model_rows(cx);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].harness, rows[0].model.id.as_str()),
            (HarnessId::Pi, "openai/gpt-5")
        );
        pickers.activate_model_index(0, cx);
        let run = pickers.resolved(cx);
        assert_eq!(run.harness, Some(HarnessId::Pi));
        assert_eq!(run.model.as_deref(), Some("openai/gpt-5"));
    });
    cx.update(|cx| {
        let config = state
            .read(cx)
            .selected_chat_row()
            .and_then(|c| c.config.clone())
            .unwrap();
        assert_eq!(config.harness, HarnessId::Pi);
        assert_eq!(config.model.as_deref(), Some("openai/gpt-5"));
    });
}

/// A failed catalog load is tried again on its own, sooner at first: the
/// chip names its model without the picker being opened (§14.3).
#[test]
fn failed_catalog_loads_retry_on_their_own_with_a_growing_wait() {
    use std::time::{Duration, Instant};
    assert_eq!(
        (1..=8)
            .map(super::loads::catalog_retry_delay)
            .collect::<Vec<_>>(),
        [2, 4, 8, 16, 32, 60, 60, 60].map(Duration::from_secs)
    );
    let mut retries = super::loads::CatalogRetries::default();
    let now = Instant::now();
    let pi = Some(HarnessId::Pi);
    assert!(retries.due(pi, now), "never failed: loads");
    assert_eq!(retries.failed(pi, now), Duration::from_secs(2));
    assert!(!retries.due(pi, now + Duration::from_secs(1)));
    assert!(retries.due(pi, now + Duration::from_secs(2)));
    assert!(retries.due(None, now), "the harness list is its own slot");
    assert_eq!(retries.failed(pi, now), Duration::from_secs(4));
    retries.succeeded(pi);
    assert!(retries.due(pi, now));
    assert_eq!(
        retries.failed(pi, now),
        Duration::from_secs(2),
        "a success starts over"
    );
}

/// A native chat's picks keep its row's shape (`claude-code`, the Claude
/// Code id) and the effort reaches the run request unchanged.
#[gpui::test]
fn native_claude_chat_picks_round_trip_into_the_run(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;

    cx.update(crate::widgets::text_input::init);
    let (state, pickers) = cx.update(|cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new();
            state.local_device_id = Some("local-mac".into());
            state.chats.push(
                serde_json::from_value(serde_json::json!({
                    "id": "native-1", "deviceId": "local-mac", "archived": false,
                    "createdAt": chrono::Utc::now(), "runtime": "claude-sdk",
                    "config": {
                        "harness": "claude-code", "model": "claude-opus-5-5",
                        "reasoning": "high", "sandbox": "workspace-write",
                    },
                }))
                .unwrap(),
            );
            state.selected_chat = Some("native-1".into());
            state
        });
        let pickers = cx.new(|cx| {
            let mut pickers = Pickers::new(state.clone(), cx);
            // No engine: `update_chat_config` stamps the row only.
            pickers.set_side_chat();
            pickers
        });
        (state, pickers)
    });
    let ladder = vec![
        ReasoningLevel::Low,
        ReasoningLevel::Medium,
        ReasoningLevel::High,
        ReasoningLevel::XHigh,
        ReasoningLevel::Max,
    ];
    let row = |id: &str, label: &str, levels: Vec<ReasoningLevel>| Model {
        reasoning_levels: levels,
        ..bare_model(id, label)
    };
    pickers.update(cx, |pickers, cx| {
        pickers.store_models(
            HarnessId::Pi,
            Loadable::Ready(vec![
                row("openai/gpt-5", "GPT-5", ladder.clone()),
                row(
                    "claude-bridge/claude-opus-5-5",
                    "Claude Opus 5.5",
                    ladder.clone(),
                ),
                row(
                    "claude-bridge/claude-fable-5-2",
                    "Claude Fable 5.2",
                    ladder.clone(),
                ),
            ]),
        );
        pickers.pick_reasoning(ReasoningLevel::Max, cx);
        let run = pickers.resolved(cx);
        assert_eq!(run.harness, Some(HarnessId::ClaudeCode));
        assert_eq!(run.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(run.reasoning, Some(ReasoningLevel::Max));
        pickers.pick_model("claude-fable-5-2".into(), cx);
        let run = pickers.resolved(cx);
        assert_eq!(run.model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(run.reasoning, Some(ReasoningLevel::Max));
    });
    cx.update(|cx| {
        let config = state
            .read(cx)
            .selected_chat_row()
            .and_then(|c| c.config.clone())
            .unwrap();
        assert_eq!(config.harness, HarnessId::ClaudeCode);
        assert_eq!(config.model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(config.reasoning, Some(ReasoningLevel::Max));
    });
}

/// The model list names its group only where the rows don't: over a
/// provider's plain list, never over search hits or the favorites (their
/// sublines name each row's provider).
#[test]
fn the_plain_model_list_is_headed_by_its_provider() {
    assert_eq!(
        model_list_heading(false, false, Some("claude-bridge"), None).as_deref(),
        Some("Claude subscription")
    );
    assert_eq!(
        model_list_heading(false, false, Some("openai-codex"), None).as_deref(),
        Some("ChatGPT")
    );
    assert_eq!(
        model_list_heading(true, false, Some("claude-bridge"), None),
        None
    );
    assert_eq!(
        model_list_heading(false, true, Some("claude-bridge"), None),
        None
    );
    assert_eq!(model_list_heading(false, false, None, None), None);
}

/// protocol/vectors/model-group-headers-v1.json: a group's one detail (agy's
/// tier) is said once, in its header (audit A16c, round 7).
#[test]
fn model_group_header_vectors() {
    let root: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/model-group-headers-v1.json"
    ))
    .unwrap();
    for case in root["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let rows: Vec<Model> = case["details"]
            .as_array()
            .unwrap()
            .iter()
            .map(|detail| Model {
                group_detail: detail.as_str().map(str::to_owned),
                ..bare_model("m", "M")
            })
            .collect();
        let heading =
            model_list_heading(false, false, case["provider"].as_str(), group_detail(&rows));
        assert_eq!(heading.as_deref(), case["heading"].as_str(), "{name}");
    }
}

/// docs/design/antigravity.md §Q1, §9: a Pi chat lists the host's
/// Antigravity group once the host answers with agy models, and a pick from
/// it stays a draft (the row keeps Pi) that the send carries as
/// `harness: "antigravity"`; an agy chat's pick of a Pi model is sent with
/// `modelOptions.switchRuntime`, and picking agy again drops the draft.
#[gpui::test]
fn antigravity_picks_hand_off_on_the_send(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;

    cx.update(crate::widgets::text_input::init);
    let chat_row = |id: &str, harness: &str, model: &str| -> cypher_proto::Chat {
        serde_json::from_value(serde_json::json!({
            "id": id, "deviceId": "local-mac", "archived": false,
            "createdAt": chrono::Utc::now(),
            "config": {
                "harness": harness, "model": model,
                "reasoning": "low", "sandbox": "workspace-write",
            },
        }))
        .unwrap()
    };
    let (state, pickers) = cx.update(|cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new();
            state.local_device_id = Some("local-mac".into());
            state.chats.push(chat_row("pi-1", "pi", "openai/gpt-5"));
            state
                .chats
                .push(chat_row("agy-1", "antigravity", "gemini-4-hydrogen"));
            state.selected_chat = Some("pi-1".into());
            state
        });
        let pickers = cx.new(|cx| {
            let mut pickers = Pickers::new(state.clone(), cx);
            pickers.set_side_chat();
            pickers
        });
        (state, pickers)
    });
    let row_harness = |cx: &mut gpui::TestAppContext| {
        cx.update(|cx| {
            state
                .read(cx)
                .selected_chat_row()
                .and_then(|c| c.config.as_ref().map(|c| c.harness))
        })
    };
    pickers.update(cx, |pickers, cx| {
        pickers.harnesses = Loadable::Ready(vec![HarnessDescriptor {
            id: HarnessId::Pi,
            name: "Pi".into(),
            supports_steering: true,
            steering_mode: cypher_proto::SteeringMode::StepBoundary,
            reasoning_levels: Vec::new(),
            installed: true,
            enabled: Some(true),
        }]);
        pickers.store_models(
            HarnessId::Pi,
            Loadable::Ready(vec![bare_model("openai/gpt-5", "GPT-5")]),
        );
        // Off on the host: no group.
        pickers.store_models(HarnessId::Antigravity, Loadable::Ready(Vec::new()));
        assert_eq!(pickers.provider_tabs(cx), vec!["openai"]);
        let mut agy = bare_model("gemini-4-hydrogen", "Gemini 4 Hydrogen");
        agy.reasoning_levels = vec![
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
            ReasoningLevel::XHigh,
        ];
        pickers.store_models(HarnessId::Antigravity, Loadable::Ready(vec![agy]));
        assert_eq!(pickers.provider_tabs(cx), vec!["openai", "antigravity"]);
        pickers.pick_provider("antigravity".into(), cx);
        let rows = pickers.visible_model_rows(cx);
        assert_eq!(
            (rows[0].harness, rows[0].model.id.as_str()),
            (HarnessId::Antigravity, "gemini-4-hydrogen")
        );
        pickers.activate_model_index(0, cx);
        let run = pickers.resolved(cx);
        assert_eq!(run.harness, Some(HarnessId::Antigravity));
        assert_eq!(run.model.as_deref(), Some("gemini-4-hydrogen"));
        assert!(
            !run.model_options
                .contains_key(cypher_proto::SWITCH_RUNTIME_OPTION)
        );
        // An effort pick before the send stays with the draft.
        pickers.pick_reasoning(ReasoningLevel::High, cx);
        assert_eq!(pickers.resolved(cx).reasoning, Some(ReasoningLevel::High));
    });
    assert_eq!(
        row_harness(cx),
        Some(HarnessId::Pi),
        "the row waits for the send"
    );

    // An Antigravity chat moving to Pi.
    pickers.update(cx, |pickers, cx| {
        pickers
            .state
            .update(cx, |state, _| state.selected_chat = Some("agy-1".into()));
        pickers.sync_draft_owner(Some("agy-1".into()));
        assert_eq!(pickers.resolved(cx).harness, Some(HarnessId::Antigravity));
        assert_eq!(pickers.provider_tabs(cx), vec!["openai", "antigravity"]);
        pickers.pick_provider("openai".into(), cx);
        pickers.activate_model_index(0, cx);
        let run = pickers.resolved(cx);
        assert_eq!(run.harness, Some(HarnessId::Pi));
        assert_eq!(run.model.as_deref(), Some("openai/gpt-5"));
        assert_eq!(
            run.model_options.get(cypher_proto::SWITCH_RUNTIME_OPTION),
            Some(&serde_json::Value::Bool(true))
        );
        // Picked back: no draft, no switch.
        pickers.pick_provider("antigravity".into(), cx);
        pickers.activate_model_index(0, cx);
        let run = pickers.resolved(cx);
        assert_eq!(run.harness, Some(HarnessId::Antigravity));
        assert!(
            !run.model_options
                .contains_key(cypher_proto::SWITCH_RUNTIME_OPTION)
        );
    });
    assert_eq!(row_harness(cx), Some(HarnessId::Antigravity));
}

#[test]
fn antigravity_crossings_and_the_switch_flag() {
    use HarnessId::{Antigravity, ClaudeCode, Pi};
    assert!(agy_crossing(Pi, Antigravity));
    assert!(agy_crossing(ClaudeCode, Antigravity));
    assert!(agy_crossing(Antigravity, Pi));
    assert!(!agy_crossing(Antigravity, Antigravity));
    assert!(
        !agy_crossing(ClaudeCode, Pi),
        "Claude/Pi moves write the row as before"
    );
    assert!(switch_runtime_needed(Some(Antigravity), Some(Pi)));
    assert!(switch_runtime_needed(Some(Antigravity), Some(ClaudeCode)));
    assert!(!switch_runtime_needed(Some(Antigravity), Some(Antigravity)));
    assert!(!switch_runtime_needed(Some(Pi), Some(Antigravity)));
    assert!(!switch_runtime_needed(None, Some(Pi)));
    assert_eq!(
        model_provider_id(Antigravity, "gemini-4-hydrogen"),
        "antigravity"
    );
    assert_eq!(provider_display_name("antigravity").as_ref(), "Antigravity");
    assert_eq!(
        harness_brand_icon(Antigravity).0,
        crate::kit::icons::ANTIGRAVITY_MARK
    );
}

/// Audit A16a: in a new draft, clicking a runtime's rail tab only to look at
/// its models must not change the draft's model; picking a row does.
#[gpui::test]
fn browsing_a_rail_tab_leaves_the_drafts_pick(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;

    cx.update(crate::widgets::text_input::init);
    let pickers = cx.update(|cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new();
            state.local_device_id = Some("local-mac".into());
            state
        });
        cx.new(|cx| Pickers::new(state.clone(), cx))
    });
    let descriptor = |id: HarnessId, name: &str| HarnessDescriptor {
        id,
        name: name.into(),
        supports_steering: true,
        steering_mode: cypher_proto::SteeringMode::StepBoundary,
        reasoning_levels: Vec::new(),
        installed: true,
        enabled: Some(true),
    };
    pickers.update(cx, |pickers, cx| {
        pickers.harnesses = Loadable::Ready(vec![
            descriptor(HarnessId::Pi, "Pi"),
            descriptor(HarnessId::Antigravity, "Antigravity"),
        ]);
        pickers.store_models(
            HarnessId::Pi,
            Loadable::Ready(vec![bare_model("openai/gpt-5", "GPT-5")]),
        );
        pickers.store_models(
            HarnessId::Antigravity,
            Loadable::Ready(vec![bare_model("gemini-4-neon", "Gemini 4 Neon")]),
        );
        pickers.pick_harness(HarnessId::Pi, cx);
        pickers.pick_model("openai/gpt-5".into(), cx);
        let before = pickers.resolved(cx);
        assert_eq!(before.harness, Some(HarnessId::Pi));

        pickers.pick_provider("antigravity".into(), cx);
        let browsing = pickers.resolved(cx);
        assert_eq!(browsing.harness, Some(HarnessId::Pi), "browsing kept Pi");
        assert_eq!(browsing.model.as_deref(), Some("openai/gpt-5"));
        let rows = pickers.visible_model_rows(cx);
        assert_eq!(
            (rows[0].harness, rows[0].model.id.as_str()),
            (HarnessId::Antigravity, "gemini-4-neon"),
            "the tab shows the group it was opened on"
        );

        pickers.activate_model_index(0, cx);
        let picked = pickers.resolved(cx);
        assert_eq!(picked.harness, Some(HarnessId::Antigravity));
        assert_eq!(picked.model.as_deref(), Some("gemini-4-neon"));

        // Audit A5: with the host's permission control off, the agy pick
        // carries the blocker the composer dims Send by; a Pi pick doesn't.
        pickers.agy_control = Some((pickers.space_target(cx), "off".into()));
        assert!(pickers.agy_send_blocker(cx).is_some());
        pickers.agy_control = Some((pickers.space_target(cx), "on".into()));
        assert!(pickers.agy_send_blocker(cx).is_none());
        pickers.agy_control = Some((pickers.space_target(cx), "off".into()));
        pickers.pick_harness(HarnessId::Pi, cx);
        assert!(pickers.agy_send_blocker(cx).is_none());
    });
}

/// Round 6 N3: another chat coming to the front re-reads its host's agy
/// status once one was read; the same selection, or a host that never
/// offered agy, asks nothing.
#[test]
fn a_selection_change_rereads_the_agy_status() {
    let a = Some("a".to_owned());
    let b = Some("b".to_owned());
    assert!(Pickers::agy_control_reread_wanted(true, &a, &b));
    assert!(Pickers::agy_control_reread_wanted(true, &a, &None));
    assert!(Pickers::agy_control_reread_wanted(true, &None, &a));
    assert!(!Pickers::agy_control_reread_wanted(true, &a, &a));
    assert!(!Pickers::agy_control_reread_wanted(false, &a, &b));
}

fn eligible_computer_use_status(
    platform_supported: bool,
    desktop_host_active: bool,
    enabled: bool,
) -> cypher_proto::ComputerUseStatus {
    cypher_proto::ComputerUseStatus {
        platform_supported,
        desktop_host_active,
        enabled,
        eligible: platform_supported && desktop_host_active && enabled,
        screen_recording: cypher_proto::ComputerUsePermissionState::Granted,
        accessibility: cypher_proto::ComputerUsePermissionState::Granted,
        ready: platform_supported && desktop_host_active && enabled,
        reason: None,
        active_lock: None,
        default_model: None,
        background_only: None,
        show_cursor: None,
    }
}

fn cu_tool_transcript_entry(tool_name: &str) -> cypher_doc::SessionMessageEntry {
    cypher_doc::SessionMessageEntry {
        id: format!("msg-{tool_name}"),
        role: cypher_doc::MessageRole::Assistant,
        parts: vec![cypher_doc::MessagePart::Tool {
            id: format!("call-{tool_name}"),
            call: cypher_proto::ToolCall::Unknown {
                name: tool_name.into(),
                input: Some(serde_json::json!({})),
            },
            is_error: false,
            resolved: true,
            output: Some("ok".into()),
            progress: None,
            diff: None,
            output_ref: None,
            output_bytes: None,
            diff_ref: None,
            diff_stats: None,
            permission: None,
        }],
        created_at: 1,
        device_id: "local-mac".into(),
        status: None,
        continuation_of: None,
        completed_at: None,
        comments: Vec::new(),
        models: Vec::new(),
        turn_changes: None,
        recovery: None,
    }
}

struct PickerHarnessView {
    pickers: Entity<Pickers>,
    width: f32,
}

impl gpui::Render for PickerHarnessView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_end()
            .items_end()
            .p(px(16.0))
            .child(div().w(px(self.width)).child(self.pickers.clone()))
    }
}

fn redraw_visual(visual: &mut gpui::VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
    });
    visual.run_until_parked();
}

fn seed_cu_catalog(pickers: &mut Pickers, cx: &App) {
    let descriptor = |id: HarnessId, name: &str| HarnessDescriptor {
        id,
        name: name.into(),
        supports_steering: true,
        steering_mode: cypher_proto::SteeringMode::StepBoundary,
        reasoning_levels: Vec::new(),
        installed: true,
        enabled: Some(true),
    };
    pickers.catalog_owner = pickers
        .space_target(cx)
        .or_else(|| pickers.state.read(cx).local_device_id.clone());
    pickers.harnesses = Loadable::Ready(vec![descriptor(HarnessId::Pi, "Pi")]);
    let mut opus = bare_model("claude-bridge/claude-opus-5-5", "Claude Opus 5.5");
    opus.reasoning_levels = vec![ReasoningLevel::Medium, ReasoningLevel::High];
    let mut terra = bare_model("openai-codex/gpt-6.1-terra", "GPT-6.1 Terra");
    terra.reasoning_levels = vec![
        ReasoningLevel::Minimal,
        ReasoningLevel::Low,
        ReasoningLevel::Medium,
        ReasoningLevel::High,
        ReasoningLevel::XHigh,
    ];
    let haiku = bare_model("claude-bridge/claude-haiku-5-5", "Claude Haiku 5.5");
    pickers.store_models(HarnessId::Pi, Loadable::Ready(vec![opus, haiku, terra]));
    let mut flash = bare_model("gemini-4-flash", "Gemini 4 Flash");
    flash.reasoning_levels = vec![
        ReasoningLevel::Low,
        ReasoningLevel::Medium,
        ReasoningLevel::High,
        ReasoningLevel::Max,
    ];
    let neon = bare_model("gemini-4-neon", "Gemini 4 Neon");
    pickers.store_models(HarnessId::Antigravity, Loadable::Ready(vec![flash, neon]));
}

#[test]
fn computer_use_pure_helpers_summary_tooltip_fast_and_matching() {
    let labels = |id: &str| match id {
        "openai-codex/gpt-6.1-terra" => Some("GPT-6.1 Terra"),
        "claude-haiku-5-5" => Some("Claude Haiku 5.5"),
        "gemini-4-flash" => Some("Gemini 4 Flash"),
        _ => None,
    };

    let host_choice = cypher_proto::ComputerUseModelChoice::new(
        Some(HarnessId::Pi),
        "openai-codex/gpt-6.1-terra",
        Some(ReasoningLevel::Low),
    );
    assert_eq!(computer_use_summary(None, labels), "Follow chat");
    assert_eq!(
        computer_use_pill_tooltip(None, None, labels),
        "Computer Use · Default (Follow chat)"
    );
    assert_eq!(
        computer_use_pill_tooltip(None, Some(&host_choice), labels),
        "Computer Use · Default (GPT-6.1 Terra · Low)"
    );
    let off = ChatComputerUseConfig::disabled();
    assert_eq!(computer_use_summary(Some(&off), labels), "Off");
    assert_eq!(
        computer_use_pill_tooltip(Some(&off), Some(&host_choice), labels),
        "Computer Use · Off"
    );
    let follow = ChatComputerUseConfig::follow_chat();
    assert_eq!(
        computer_use_pill_tooltip(Some(&follow), Some(&host_choice), labels),
        "Computer Use · Follow chat"
    );

    let dedicated =
        ChatComputerUseConfig::dedicated(Some(HarnessId::Pi), "openai-codex/gpt-6.1-terra", None);
    assert_eq!(
        computer_use_summary(Some(&dedicated), labels),
        "GPT-6.1 Terra · Low"
    );
    assert_eq!(
        computer_use_pill_tooltip(Some(&dedicated), None, labels),
        "Computer Use · GPT-6.1 Terra · Low"
    );
    let med = ChatComputerUseConfig::dedicated(
        Some(HarnessId::Antigravity),
        "gemini-4-flash",
        Some(ReasoningLevel::Medium),
    );
    assert_eq!(
        computer_use_summary(Some(&med), labels),
        "Gemini 4 Flash · Medium"
    );

    // Fallback when label is unknown strips provider prefix cleanly.
    let unknown = ChatComputerUseConfig::dedicated(
        Some(HarnessId::Pi),
        "custom-gw/fast-vision-v2",
        Some(ReasoningLevel::Minimal),
    );
    assert_eq!(
        computer_use_summary(Some(&unknown), labels),
        "fast-vision-v2 · Minimal"
    );

    // Fast model heuristic highlights fast models without flagging flagship rows.
    assert!(is_fast_computer_use_model(&bare_model(
        "openai-codex/gpt-6.1-terra",
        "GPT-6.1 Terra"
    )));
    assert!(is_fast_computer_use_model(&bare_model(
        "claude-bridge/claude-haiku-5-5",
        "Claude Haiku 5.5"
    )));
    assert!(is_fast_computer_use_model(&bare_model(
        "gemini-4-flash",
        "Gemini 4 Flash"
    )));
    assert!(!is_fast_computer_use_model(&bare_model(
        "claude-bridge/claude-opus-5-5",
        "Claude Opus 5.5"
    )));
    assert!(!is_fast_computer_use_model(&bare_model(
        "gemini-4-neon",
        "Gemini 4 Neon"
    )));

    // Cross-harness & Claude subscription twin matching.
    let cc = ChatComputerUseConfig::dedicated(
        Some(HarnessId::ClaudeCode),
        "claude-haiku-5-5",
        Some(ReasoningLevel::Low),
    );
    assert!(computer_use_model_matches(
        &cc,
        HarnessId::Pi,
        "claude-bridge/claude-haiku-5-5"
    ));
    let agy_prefixed = ChatComputerUseConfig::dedicated(None, "antigravity/gemini-4-flash", None);
    assert!(computer_use_model_matches(
        &agy_prefixed,
        HarnessId::Antigravity,
        "gemini-4-flash"
    ));

    // Normalization preserves explicit Follow chat (distinct from None = Use host default)
    // and strips harness/reasoning when disabled or following chat.
    assert_eq!(
        normalize_computer_use_config(ChatComputerUseConfig::follow_chat()),
        ChatComputerUseConfig::follow_chat()
    );
    assert_eq!(
        normalize_computer_use_config(ChatComputerUseConfig::disabled()),
        ChatComputerUseConfig::disabled()
    );
    let mut dirty =
        ChatComputerUseConfig::dedicated(Some(HarnessId::Pi), "   ", Some(ReasoningLevel::Medium));
    dirty.background_only = Some(true);
    dirty.show_cursor = Some(false);
    let mut expected_follow = ChatComputerUseConfig::follow_chat();
    expected_follow.background_only = Some(true);
    expected_follow.show_cursor = Some(false);
    assert_eq!(
        normalize_computer_use_config(dirty.clone()),
        expected_follow
    );
    dirty.enabled = false;
    assert_eq!(
        normalize_computer_use_config(dirty),
        ChatComputerUseConfig::disabled()
    );
}

#[gpui::test]
fn chat_model_picker_has_slider_inline_options_merged_chip_suffix_and_no_cu_chrome(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::AppContext;

    let (state, pickers) = cx.update(|cx| {
        cx.set_reduce_motion(true);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        let state = cx.new(|_| {
            let mut s = AppState::new();
            s.local_device_id = Some("local-mac".into());
            s.computer_use = Some(eligible_computer_use_status(true, true, true));
            s
        });
        let pickers = cx.new(|cx| {
            let mut p = Pickers::new(state.clone(), cx);
            p.catalog_owner = Some("local-mac".into());
            p.harnesses = Loadable::Ready(vec![HarnessDescriptor {
                id: HarnessId::Pi,
                name: "Pi".into(),
                supports_steering: true,
                steering_mode: cypher_proto::SteeringMode::StepBoundary,
                reasoning_levels: Vec::new(),
                installed: true,
                enabled: Some(true),
            }]);
            let mut neon = bare_model("openai-codex/gemini-4-neon", "Gemini 4 Neon");
            neon.description =
                Some("Verbose description that must never create a second row line".into());
            neon.reasoning_levels = vec![
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::Max,
            ];
            neon.options = vec![
                ModelOption {
                    id: "speed".into(),
                    label: "Speed".into(),
                    choices: vec![
                        ModelOptionChoice {
                            id: "normal".into(),
                            label: "Normal".into(),
                        },
                        ModelOptionChoice {
                            id: "fast".into(),
                            label: "Fast".into(),
                        },
                    ],
                    default_choice: "normal".into(),
                },
                ModelOption {
                    id: "contextWindow".into(),
                    label: "Context Window".into(),
                    choices: vec![
                        ModelOptionChoice {
                            id: "200k".into(),
                            label: "200K".into(),
                        },
                        ModelOptionChoice {
                            id: "1m".into(),
                            label: "1M".into(),
                        },
                    ],
                    default_choice: "200k".into(),
                },
                ModelOption {
                    id: "mode".into(),
                    label: "Mode".into(),
                    choices: vec![
                        ModelOptionChoice {
                            id: "agent".into(),
                            label: "Agent".into(),
                        },
                        ModelOptionChoice {
                            id: "plan".into(),
                            label: "Plan".into(),
                        },
                    ],
                    default_choice: "agent".into(),
                },
            ];
            let flash = bare_model("openai-codex/gemini-4-flash", "Gemini 4 Flash");
            p.store_models(HarnessId::Pi, Loadable::Ready(vec![neon, flash]));
            p
        });
        (state, pickers)
    });

    let window = cx.open_window(gpui::size(px(800.0), px(720.0)), |_, _| PickerHarnessView {
        pickers: pickers.clone(),
        width: 560.0,
    });
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    redraw_visual(&mut visual);

    // Standalone Traits chip is gone; model chip carries the concise suffix.
    assert!(visual.debug_bounds("picker-traits").is_none());
    assert!(visual.debug_bounds("picker-model").is_some());
    assert!(visual.debug_bounds("picker-model-suffix").is_some());

    // Open Chat Model Picker.
    let model_btn = visual.debug_bounds("picker-model").expect("model chip");
    visual.simulate_click(model_btn.center(), Default::default());
    redraw_visual(&mut visual);

    assert!(visual.debug_bounds("model-picker-popover").is_some());
    let row0 = visual
        .debug_bounds("model-row-0")
        .expect("single-line row 0");
    assert!(
        f32::from(row0.size.height) >= 39.0 && (f32::from(row0.size.height) - 40.0).abs() <= 1.0,
        "model rows must be spacious 40px rows, got {:?}",
        row0.size.height
    );
    let thinking_block = visual
        .debug_bounds("model-thinking-block")
        .expect("independent model Thinking block");
    let options_block = visual
        .debug_bounds("model-options-block")
        .expect("independent model options block");
    assert!(
        options_block.top() > thinking_block.bottom(),
        "model options block must sit strictly below Thinking block without overlap"
    );
    assert!(visual.debug_bounds("model-thinking-slider").is_some());
    assert!(visual.debug_bounds("model-option-speed").is_some());
    assert!(visual.debug_bounds("model-option-contextWindow").is_some());
    assert!(visual.debug_bounds("model-option-mode-agent").is_some());
    assert!(visual.debug_bounds("model-option-mode-plan").is_some());

    // ZERO CU switch or CU controls inside Chat Model Picker!
    assert!(visual.debug_bounds("cu-popover-session-toggle").is_none());
    assert!(visual.debug_bounds("cu-popover-footer-toggle").is_none());
    assert!(visual.debug_bounds("cu-opt-background-only").is_none());
    assert!(visual.debug_bounds("cu-opt-cursor").is_none());
    assert!(visual.debug_bounds("model-cu-footer").is_none());

    // 1. Click a tick label on the Thinking slider -> updates reasoning, keeps popover open!
    let low_tick = visual
        .debug_bounds("model-thinking-low")
        .expect("Low tick on Thinking slider");
    visual.simulate_click(low_tick.center(), Default::default());
    redraw_visual(&mut visual);
    assert!(
        visual.debug_bounds("model-picker-popover").is_some(),
        "adjusting Thinking must keep Chat Model Picker open"
    );
    pickers.read_with(&visual, |p, cx| {
        assert_eq!(p.resolved(cx).reasoning, Some(ReasoningLevel::Low));
    });

    // 2. Drag along the Thinking slider track to the right edge -> snaps to Max!
    let track = visual
        .debug_bounds("model-thinking-track")
        .expect("Thinking slider track");
    let left_pt = gpui::point(track.left() + px(10.0), track.center().y);
    let right_pt = gpui::point(track.right() - px(4.0), track.center().y);
    visual.simulate_mouse_down(left_pt, gpui::MouseButton::Left, Default::default());
    visual.simulate_mouse_move(right_pt, Some(gpui::MouseButton::Left), Default::default());
    visual.simulate_mouse_up(right_pt, gpui::MouseButton::Left, Default::default());
    redraw_visual(&mut visual);
    assert!(visual.debug_bounds("model-picker-popover").is_some());
    pickers.read_with(&visual, |p, cx| {
        assert_eq!(p.resolved(cx).reasoning, Some(ReasoningLevel::Max));
    });

    // 3. Toggle binary options (Fast, 1M) and peer option (Plan) in one click -> keeps popover open!
    let fast_pill = visual
        .debug_bounds("model-option-speed")
        .expect("Fast pill");
    visual.simulate_click(fast_pill.center(), Default::default());
    redraw_visual(&mut visual);
    let ctx_pill = visual
        .debug_bounds("model-option-contextWindow")
        .expect("1M pill");
    visual.simulate_click(ctx_pill.center(), Default::default());
    redraw_visual(&mut visual);
    let plan_pill = visual
        .debug_bounds("model-option-mode-plan")
        .expect("Plan pill");
    visual.simulate_click(plan_pill.center(), Default::default());
    redraw_visual(&mut visual);

    assert!(visual.debug_bounds("model-picker-popover").is_some());
    pickers.read_with(&visual, |p, cx| {
        let resolved = p.resolved(cx);
        assert_eq!(
            resolved.model_options.get("speed").and_then(|v| v.as_str()),
            Some("fast")
        );
        assert_eq!(
            resolved
                .model_options
                .get("contextWindow")
                .and_then(|v| v.as_str()),
            Some("1m")
        );
        assert_eq!(
            resolved.model_options.get("mode").and_then(|v| v.as_str()),
            Some("plan")
        );
    });

    // 4. Narrow mode hides the model chip suffix without breaking the trigger.
    pickers.update(&mut visual, |p, cx| p.set_narrow(true, cx));
    redraw_visual(&mut visual);
    assert!(visual.debug_bounds("picker-model-suffix").is_none());
    let _ = state;
}

#[gpui::test]
fn model_picker_is_pure_and_cu_pill_only_appears_for_cu_active_or_used_sessions(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::AppContext;

    let (state, pickers) = cx.update(|cx| {
        cx.set_reduce_motion(true);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        let state = cx.new(|_| {
            let mut s = AppState::new();
            s.local_device_id = Some("local-mac".into());
            s.computer_use = Some(eligible_computer_use_status(true, true, true));
            s.spaces.push(
                serde_json::from_value(serde_json::json!({
                    "id": "space-local", "deviceId": "local-mac", "path": "/repo-local",
                    "gitDetected": true, "createdAt": chrono::Utc::now(),
                }))
                .unwrap(),
            );
            s.selected_space = Some("space-local".into());
            s
        });
        let pickers = cx.new(|cx| {
            let mut p = Pickers::new(state.clone(), cx);
            // Even if legacy composer-defaults.json had a sticky per-session CU override,
            // new sessions must always resolve `computer_use: None` (inherit Settings default).
            p.defaults.computer_use = Some(ChatComputerUseConfig::disabled());
            seed_cu_catalog(&mut p, cx);
            p
        });
        (state, pickers)
    });

    let window = cx.open_window(gpui::size(px(800.0), px(640.0)), |_, _| PickerHarnessView {
        pickers: pickers.clone(),
        width: 560.0,
    });
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    redraw_visual(&mut visual);

    // 1. New-session canvas: ZERO CU pill, ZERO monitor icon inside picker-model,
    //    normal model popover is completely pure (no CU footer!), and new sessions
    //    inherit host default (`computer_use: None`) instead of copying ComposerDefaults.
    pickers.read_with(&visual, |p, cx| {
        assert_eq!(
            p.resolved(cx).chat_config().and_then(|c| c.computer_use),
            None,
            "new sessions must default to computer_use: None (inherit Settings default)"
        );
    });
    assert!(visual.debug_bounds("picker-computer-use").is_none());
    assert!(
        visual
            .debug_bounds("picker-model-computer-use-icon")
            .is_none()
    );
    let model_btn = visual.debug_bounds("picker-model").expect("model chip");
    visual.simulate_click(model_btn.center(), Default::default());
    redraw_visual(&mut visual);
    assert!(
        visual.debug_bounds("model-cu-footer").is_none(),
        "normal model picker must remain pure without CU footer"
    );
    pickers.update(&mut visual, |p, cx| p.close(cx));
    redraw_visual(&mut visual);

    // 2. Normal existing local chat that has NEVER used CU -> ZERO CU pill!
    state.update(&mut visual, |s, cx| {
        s.chats.push(
            serde_json::from_value(serde_json::json!({
                "id": "chat-normal", "deviceId": "local-mac", "archived": false,
                "createdAt": chrono::Utc::now(),
                "config": {
                    "harness": "pi", "model": "claude-bridge/claude-opus-5-5",
                    "reasoning": "high", "sandbox": "workspace-write",
                },
            }))
            .unwrap(),
        );
        s.selected_chat = Some("chat-normal".into());
        cx.notify();
    });
    redraw_visual(&mut visual);
    assert!(
        visual.debug_bounds("picker-computer-use").is_none(),
        "normal chat without CU usage/lock/override must hide CU monitor pill"
    );

    // 3. First CU tool call arrives live in transcript (`desktop_run`) -> standalone CU pill appears!
    state.update(&mut visual, |s, cx| {
        s.set_transcript(vec![cu_tool_transcript_entry("desktop_run")]);
        cx.notify();
    });
    redraw_visual(&mut visual);
    assert!(
        visual.debug_bounds("picker-computer-use").is_some(),
        "standalone CU pill must appear live once transcript contains a CU tool call"
    );
    assert!(
        visual
            .debug_bounds("picker-model-computer-use-icon")
            .is_none(),
        "monitor icon must stay standalone, never inside picker-model"
    );

    // 4. Clearing transcript hides the pill again; acquiring active lock on this chat shows pill + lock dot!
    state.update(&mut visual, |s, cx| {
        s.set_transcript(Vec::new());
        cx.notify();
    });
    redraw_visual(&mut visual);
    assert!(visual.debug_bounds("picker-computer-use").is_none());

    state.update(&mut visual, |s, cx| {
        let mut status = eligible_computer_use_status(true, true, true);
        status.active_lock = Some(cypher_proto::ComputerUseLockHolder {
            chat_id: "chat-normal".into(),
            session_label: Some("Maps task".into()),
            acquired_at_ms: 1,
            last_activity_at_ms: 2,
        });
        s.apply_computer_use(status);
        cx.notify();
    });
    redraw_visual(&mut visual);
    assert!(visual.debug_bounds("picker-computer-use").is_some());
    assert!(
        visual
            .debug_bounds("picker-computer-use-lock-dot")
            .is_some()
    );

    // 5. Turning global Computer Use OFF hides the pill live; headless or bot chats hide it too.
    state.update(&mut visual, |s, cx| {
        s.apply_computer_use(eligible_computer_use_status(true, true, false));
        cx.notify();
    });
    redraw_visual(&mut visual);
    assert!(visual.debug_bounds("picker-computer-use").is_none());

    // 6. Chat with an explicit per-session CU override shows the pill even with empty transcript.
    state.update(&mut visual, |s, cx| {
        s.apply_computer_use(eligible_computer_use_status(true, true, true));
        s.chats.push(
            serde_json::from_value(serde_json::json!({
                "id": "chat-override", "deviceId": "local-mac", "archived": false,
                "createdAt": chrono::Utc::now(),
                "config": {
                    "harness": "pi", "model": "claude-bridge/claude-opus-5-5",
                    "reasoning": "high", "sandbox": "workspace-write",
                    "computerUse": { "enabled": false }
                },
            }))
            .unwrap(),
        );
        s.selected_chat = Some("chat-override".into());
        cx.notify();
    });
    redraw_visual(&mut visual);
    assert!(
        visual.debug_bounds("picker-computer-use").is_some(),
        "chat with explicit per-session override must display standalone CU pill"
    );
}

#[gpui::test]
fn standalone_cu_popover_unified_soft_inset_slider_options_lock_stop_and_bottom_toggle(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::AppContext;

    let opened_settings = std::rc::Rc::new(std::cell::Cell::new(false));
    let opened_settings_obs = opened_settings.clone();
    let (state, pickers) = cx.update(|cx| {
        cx.set_reduce_motion(true);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        let state = cx.new(|_| {
            let mut s = AppState::new();
            s.local_device_id = Some("local-mac".into());
            let mut status = eligible_computer_use_status(true, true, true);
            status.default_model = Some(cypher_proto::ComputerUseModelChoice::new(
                Some(HarnessId::Pi),
                "openai-codex/gpt-6.1-terra",
                Some(ReasoningLevel::Low),
            ));
            s.computer_use = Some(status);
            s.chats.push(
                serde_json::from_value(serde_json::json!({
                    "id": "chat-cu-used", "deviceId": "local-mac", "archived": false,
                    "createdAt": chrono::Utc::now(), "runtime": "claude-sdk",
                    "config": {
                        "harness": "claude-code", "model": "claude-opus-5-5",
                        "reasoning": "high", "sandbox": "workspace-write",
                    },
                }))
                .unwrap(),
            );
            s.selected_chat = Some("chat-cu-used".into());
            s.set_transcript(vec![cu_tool_transcript_entry("desktop_windows")]);
            s
        });
        let pickers = cx.new(|cx| {
            let mut p = Pickers::new(state.clone(), cx);
            seed_cu_catalog(&mut p, cx);
            p
        });
        cx.subscribe(&pickers, move |_, event: &PickerEvent, _| {
            if matches!(event, PickerEvent::OpenComputerUseSettings) {
                opened_settings_obs.set(true);
            }
        })
        .detach();
        (state, pickers)
    });

    let window = cx.open_window(gpui::size(px(800.0), px(720.0)), |_, _| PickerHarnessView {
        pickers: pickers.clone(),
        width: 560.0,
    });
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    redraw_visual(&mut visual);

    // Tooltip reflects host default (`Settings → Computer Use`).
    pickers.read_with(&visual, |p, cx| {
        assert_eq!(
            p.computer_use_tooltip(cx).as_deref(),
            Some("Computer Use · Default (GPT-6.1 Terra · Low)")
        );
    });

    // Click standalone CU monitor pill -> opens unified divider-free soft-inset popover.
    let cu_btn = visual
        .debug_bounds("picker-computer-use")
        .expect("standalone CU pill");
    visual.simulate_click(cu_btn.center(), Default::default());
    redraw_visual(&mut visual);
    assert!(visual.debug_bounds("cu-session-popover").is_some());
    let body_bounds = visual.debug_bounds("cu-popover-body").expect("top body");
    let thinking_bounds = visual
        .debug_bounds("cu-thinking-block")
        .expect("independent CU Thinking block");
    let options_bounds = visual
        .debug_bounds("cu-options-block")
        .expect("independent CU options icon tile block");
    let footer_bounds = visual
        .debug_bounds("cu-popover-footer-toggle")
        .expect("last-row CU toggle");
    assert!(
        thinking_bounds.top() > body_bounds.bottom()
            && options_bounds.top() > thinking_bounds.bottom()
            && footer_bounds.top() > options_bounds.bottom(),
        "layout order must be top model area -> Thinking block -> CU tile block -> last-row CU switch"
    );
    let cu_row0 = visual
        .debug_bounds("cu-model-row-0")
        .expect("single-line CU model row");
    assert!(
        f32::from(cu_row0.size.height) >= 39.0
            && (f32::from(cu_row0.size.height) - 40.0).abs() <= 1.0,
        "CU model rows must be spacious 40px rows, got {:?}",
        cu_row0.size.height
    );
    let tile_default = visual.debug_bounds("cu-opt-default").expect("Default tile");
    let tile_follow = visual
        .debug_bounds("cu-opt-follow-chat")
        .expect("Follow tile");
    let tile_bg = visual
        .debug_bounds("cu-opt-background-only")
        .expect("Bg only tile");
    let tile_cursor = visual.debug_bounds("cu-opt-cursor").expect("Cursor tile");
    let tiles = [tile_default, tile_follow, tile_bg, tile_cursor];
    for tile in tiles {
        assert!(
            (f32::from(tile.size.height) - 56.0).abs() <= 1.0,
            "CU icon tile height must be ~56px, got {:?}",
            tile.size.height
        );
        assert!(
            (f32::from(tile.top()) - f32::from(tile_default.top())).abs() <= 1.0,
            "all 4 CU icon tiles must sit on one horizontal row"
        );
        assert!(
            (f32::from(tile.size.width) - f32::from(tile_default.size.width)).abs() <= 1.5,
            "all 4 CU icon tiles must be equal width: {:?} vs {:?}",
            tile.size.width,
            tile_default.size.width
        );
    }
    let settings_btn = visual
        .debug_bounds("cu-opt-settings")
        .expect("gear settings button in footer");
    let footer_toggle = visual
        .debug_bounds("cu-popover-session-toggle")
        .expect("session toggle in footer");
    assert!(
        settings_btn.top() >= footer_bounds.top()
            && settings_btn.bottom() <= footer_bounds.bottom()
            && settings_btn.right() <= footer_toggle.left(),
        "gear settings button must sit beside the toggle in the footer row"
    );
    assert!(
        visual.debug_bounds("cu-opt-stop").is_none(),
        "Stop bar must stay hidden when this chat does not hold the active lock"
    );
    assert!(
        visual.debug_bounds("cu-popover-antigravity-hint").is_none(),
        "Antigravity hint must be completely removed"
    );

    // 1. Toggle `Background only` and `Cursor` while inheriting host default -> materializes
    //    effective dedicated model + stores real per-session options!
    let bg_btn = visual
        .debug_bounds("cu-opt-background-only")
        .expect("Background only pill");
    visual.simulate_click(bg_btn.center(), Default::default());
    redraw_visual(&mut visual);
    let cursor_btn = visual.debug_bounds("cu-opt-cursor").expect("Cursor pill");
    visual.simulate_click(cursor_btn.center(), Default::default());
    redraw_visual(&mut visual);
    state.read_with(&visual, |s, _| {
        let cu = s
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .and_then(|c| c.computer_use.as_ref())
            .expect("session override");
        assert_eq!(cu.model.as_deref(), Some("openai-codex/gpt-6.1-terra"));
        assert_eq!(cu.background_only, Some(true));
        assert_eq!(cu.show_cursor, Some(false));
    });

    // 2. Click `Follow chat` -> switches to Follow chat while preserving background_only & show_cursor,
    //    and hides cu-thinking-block (never renders an empty gray tray)!
    let follow = visual
        .debug_bounds("cu-opt-follow-chat")
        .expect("Follow chat pill");
    visual.simulate_click(follow.center(), Default::default());
    redraw_visual(&mut visual);
    assert!(
        visual.debug_bounds("cu-thinking-block").is_none(),
        "Follow chat must not render an empty cu-thinking-block tray"
    );
    state.read_with(&visual, |s, _| {
        let cu = s
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .and_then(|c| c.computer_use.as_ref())
            .expect("follow chat config");
        assert!(cu.enabled);
        assert_eq!(cu.model, None);
        assert_eq!(cu.background_only, Some(true));
        assert_eq!(cu.show_cursor, Some(false));
    });

    // 3. Pick cross-harness Antigravity model (Low..Max) -> exits Follow chat, NO Antigravity hint,
    //    defaults to High, and draggable Thinking slider commits Max (above Medium)!
    let agy_tab = visual
        .debug_bounds("cu-provider-tab-antigravity")
        .expect("antigravity tab");
    visual.simulate_click(agy_tab.center(), Default::default());
    redraw_visual(&mut visual);
    let flash_row = visual.debug_bounds("cu-model-row-0").expect("flash row");
    visual.simulate_click(flash_row.center(), Default::default());
    redraw_visual(&mut visual);
    assert!(
        visual.debug_bounds("cu-popover-antigravity-hint").is_none(),
        "Antigravity hint must never appear"
    );
    assert!(
        visual.debug_bounds("cu-thinking-high").is_some(),
        "High tick must be offered for Gemini 4 Flash"
    );
    assert!(
        visual.debug_bounds("cu-thinking-max").is_some(),
        "Max tick must be offered without Medium cap"
    );
    state.read_with(&visual, |s, _| {
        let cu = s
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .and_then(|c| c.computer_use.as_ref())
            .expect("session override");
        assert_eq!(cu.reasoning, Some(ReasoningLevel::High));
    });
    let track = visual
        .debug_bounds("cu-thinking-track")
        .expect("CU Thinking slider track");
    let left_pt = gpui::point(track.left() + px(10.0), track.center().y);
    let right_pt = gpui::point(track.right() - px(4.0), track.center().y);
    visual.simulate_mouse_down(left_pt, gpui::MouseButton::Left, Default::default());
    visual.simulate_mouse_move(right_pt, Some(gpui::MouseButton::Left), Default::default());
    visual.simulate_mouse_up(right_pt, gpui::MouseButton::Left, Default::default());
    redraw_visual(&mut visual);
    state.read_with(&visual, |s, _| {
        let cu = s
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .and_then(|c| c.computer_use.as_ref())
            .expect("session override");
        assert_eq!(cu.harness, Some(HarnessId::Antigravity));
        assert_eq!(cu.model.as_deref(), Some("gemini-4-flash"));
        assert_eq!(cu.reasoning, Some(ReasoningLevel::Max));
        assert_eq!(cu.background_only, Some(true));
        assert_eq!(cu.show_cursor, Some(false));
    });

    // 3b. Pick ladder-less model (Claude Haiku 5.5) -> persists reasoning=None and hides cu-thinking-block!
    let claude_tab = visual
        .debug_bounds("cu-provider-tab-claude-bridge")
        .expect("claude-bridge tab");
    visual.simulate_click(claude_tab.center(), Default::default());
    redraw_visual(&mut visual);
    let haiku_row = visual.debug_bounds("cu-model-row-1").expect("haiku row");
    visual.simulate_click(haiku_row.center(), Default::default());
    redraw_visual(&mut visual);
    assert!(
        visual.debug_bounds("cu-thinking-block").is_none(),
        "ladder-less model must hide cu-thinking-block instead of rendering an empty tray"
    );
    state.read_with(&visual, |s, _| {
        let cu = s
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .and_then(|c| c.computer_use.as_ref())
            .expect("haiku override");
        assert_eq!(cu.model.as_deref(), Some("claude-bridge/claude-haiku-5-5"));
        assert_eq!(cu.reasoning, None);
    });

    // 3c. Pick GPT-6.1 Terra (Minimal..XHigh) -> click XHigh tick -> persists XHigh!
    let codex_tab = visual
        .debug_bounds("cu-provider-tab-openai-codex")
        .expect("openai-codex tab");
    visual.simulate_click(codex_tab.center(), Default::default());
    redraw_visual(&mut visual);
    let terra_row = visual.debug_bounds("cu-model-row-0").expect("terra row");
    visual.simulate_click(terra_row.center(), Default::default());
    redraw_visual(&mut visual);
    let xhigh_tick = visual
        .debug_bounds("cu-thinking-xhigh")
        .expect("XHigh tick for GPT-6.1 Terra");
    visual.simulate_click(xhigh_tick.center(), Default::default());
    redraw_visual(&mut visual);
    state.read_with(&visual, |s, _| {
        let cu = s
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .and_then(|c| c.computer_use.as_ref())
            .expect("terra override");
        assert_eq!(cu.model.as_deref(), Some("openai-codex/gpt-6.1-terra"));
        assert_eq!(cu.reasoning, Some(ReasoningLevel::XHigh));
    });

    // 4. Active lock on this chat surfaces the full-width soft red `Stop` bar above the 4 tiles;
    //    releasing the lock hides it again.
    state.update(&mut visual, |s, cx| {
        let mut status = s.computer_use.clone().unwrap();
        status.active_lock = Some(cypher_proto::ComputerUseLockHolder {
            chat_id: "chat-cu-used".into(),
            session_label: Some("Maps".into()),
            acquired_at_ms: 1,
            last_activity_at_ms: 2,
        });
        s.apply_computer_use(status);
        cx.notify();
    });
    redraw_visual(&mut visual);
    let stop_bar = visual
        .debug_bounds("cu-opt-stop")
        .expect("Stop bar must appear while this session holds the active desktop lock");
    let options_block_locked = visual
        .debug_bounds("cu-options-block")
        .expect("CU options block while locked");
    let default_tile_locked = visual
        .debug_bounds("cu-opt-default")
        .expect("Default tile while locked");
    assert!(
        (f32::from(stop_bar.size.width) - f32::from(options_block_locked.size.width)).abs() <= 1.5,
        "Stop bar must span full width of cu-options-block"
    );
    assert!(
        (f32::from(stop_bar.size.height) - 34.0).abs() <= 1.0,
        "Stop bar height must be ~34px, got {:?}",
        stop_bar.size.height
    );
    assert!(
        stop_bar.bottom() < default_tile_locked.top(),
        "Stop bar must sit above the 4-column tile row"
    );

    state.update(&mut visual, |s, cx| {
        let mut status = s.computer_use.clone().unwrap();
        status.active_lock = None;
        s.apply_computer_use(status);
        cx.notify();
    });
    redraw_visual(&mut visual);
    assert!(
        visual.debug_bounds("cu-opt-stop").is_none(),
        "Stop bar must hide once the active desktop lock is released"
    );

    // 5. Toggle bottom-row CU switch OFF -> writes disabled().
    let toggle = visual
        .debug_bounds("cu-popover-session-toggle")
        .expect("bottom-row session toggle");
    visual.simulate_click(toggle.center(), Default::default());
    redraw_visual(&mut visual);
    state.read_with(&visual, |s, _| {
        let cu = s
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .and_then(|c| c.computer_use.as_ref());
        assert_eq!(cu, Some(&ChatComputerUseConfig::disabled()));
    });

    // 6. Click `Default` -> clears override back to `None` (inherits host default).
    let use_default = visual.debug_bounds("cu-opt-default").expect("Default pill");
    visual.simulate_click(use_default.center(), Default::default());
    redraw_visual(&mut visual);
    state.read_with(&visual, |s, _| {
        let cu = s
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .and_then(|c| c.computer_use.as_ref());
        assert_eq!(cu, None);
    });

    // 7. Click `⚙` icon button -> closes popover and emits PickerEvent::OpenComputerUseSettings!
    let open_settings = visual
        .debug_bounds("cu-opt-settings")
        .expect("gear settings button");
    visual.simulate_click(open_settings.center(), Default::default());
    redraw_visual(&mut visual);
    assert!(
        opened_settings.get(),
        "clicking ⚙ must emit PickerEvent::OpenComputerUseSettings"
    );
}

#[test]
fn computer_use_effective_dedicated_harness_resolves_antigravity_pi_claude_and_follow_chat() {
    use super::computer_use::effective_dedicated_cu_harness;

    assert_eq!(
        effective_dedicated_cu_harness(
            Some(HarnessId::Antigravity),
            &ChatComputerUseConfig::follow_chat()
        ),
        None
    );

    let mut disabled_agy =
        ChatComputerUseConfig::dedicated(Some(HarnessId::Antigravity), "gemini-4-flash", None);
    disabled_agy.enabled = false;
    assert_eq!(
        effective_dedicated_cu_harness(Some(HarnessId::Pi), &disabled_agy),
        None
    );

    assert_eq!(
        effective_dedicated_cu_harness(
            Some(HarnessId::Pi),
            &ChatComputerUseConfig::dedicated(Some(HarnessId::Antigravity), "gemini-4-flash", None)
        ),
        Some(HarnessId::Antigravity)
    );
    assert_eq!(
        effective_dedicated_cu_harness(
            Some(HarnessId::ClaudeCode),
            &ChatComputerUseConfig::dedicated(None, "antigravity/gemini-4-flash", None)
        ),
        Some(HarnessId::Antigravity)
    );
    assert_eq!(
        effective_dedicated_cu_harness(
            Some(HarnessId::Antigravity),
            &ChatComputerUseConfig::dedicated(None, "gemini-4-flash", None)
        ),
        Some(HarnessId::Antigravity)
    );
    assert_eq!(
        effective_dedicated_cu_harness(
            Some(HarnessId::Antigravity),
            &ChatComputerUseConfig::dedicated(
                Some(HarnessId::Pi),
                "openai-codex/gpt-6.1-terra",
                None
            )
        ),
        Some(HarnessId::Pi)
    );
    assert_eq!(
        effective_dedicated_cu_harness(
            Some(HarnessId::Antigravity),
            &ChatComputerUseConfig::dedicated(
                Some(HarnessId::Pi),
                "claude-bridge/claude-haiku-5-5",
                None
            )
        ),
        Some(HarnessId::ClaudeCode)
    );
    assert_eq!(
        effective_dedicated_cu_harness(
            Some(HarnessId::Pi),
            &ChatComputerUseConfig::dedicated(
                Some(HarnessId::ClaudeCode),
                "claude-haiku-5-5",
                None
            )
        ),
        Some(HarnessId::ClaudeCode)
    );
}

#[gpui::test]
fn model_and_cu_pickers_keep_40px_row_height_without_flex_shrink_with_many_models(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::AppContext;

    const MODEL_COUNT: usize = 14;
    let (state, pickers) = cx.update(|cx| {
        cx.set_reduce_motion(true);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        let state = cx.new(|_| {
            let mut s = AppState::new();
            s.local_device_id = Some("local-mac".into());
            s.computer_use = Some(eligible_computer_use_status(true, true, true));
            s.chats.push(
                serde_json::from_value(serde_json::json!({
                    "id": "chat-many-models", "deviceId": "local-mac", "archived": false,
                    "createdAt": chrono::Utc::now(),
                    "config": {
                        "harness": "pi", "model": "openai-codex/gpt-6-model-00",
                        "reasoning": "high", "sandbox": "workspace-write",
                    },
                }))
                .unwrap(),
            );
            s.selected_chat = Some("chat-many-models".into());
            s.set_transcript(vec![cu_tool_transcript_entry("desktop_windows")]);
            s
        });
        let pickers = cx.new(|cx| {
            let mut p = Pickers::new(state.clone(), cx);
            p.catalog_owner = Some("local-mac".into());
            p.harnesses = Loadable::Ready(vec![HarnessDescriptor {
                id: HarnessId::Pi,
                name: "Pi".into(),
                supports_steering: true,
                steering_mode: cypher_proto::SteeringMode::StepBoundary,
                reasoning_levels: Vec::new(),
                installed: true,
                enabled: Some(true),
            }]);
            let many_models: Vec<Model> = (0..MODEL_COUNT)
                .map(|i| {
                    bare_model(
                        &format!("openai-codex/gpt-6-model-{i:02}"),
                        &format!("GPT-6 Model {i:02}"),
                    )
                })
                .collect();
            p.store_models(HarnessId::Pi, Loadable::Ready(many_models));
            p
        });
        (state, pickers)
    });
    let _ = &state;

    let window = cx.open_window(gpui::size(px(800.0), px(720.0)), |_, _| PickerHarnessView {
        pickers: pickers.clone(),
        width: 560.0,
    });
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    redraw_visual(&mut visual);

    // 1. Open Chat Model Picker with 14 models (> 276px viewport) -> every row must stay 40px tall.
    const CHAT_SELECTORS: [&str; MODEL_COUNT] = [
        "model-row-0",
        "model-row-1",
        "model-row-2",
        "model-row-3",
        "model-row-4",
        "model-row-5",
        "model-row-6",
        "model-row-7",
        "model-row-8",
        "model-row-9",
        "model-row-10",
        "model-row-11",
        "model-row-12",
        "model-row-13",
    ];
    let model_btn = visual.debug_bounds("picker-model").expect("model chip");
    visual.simulate_click(model_btn.center(), Default::default());
    redraw_visual(&mut visual);
    assert!(visual.debug_bounds("model-picker-popover").is_some());
    let mut checked_chat_rows = 0usize;
    for sel in CHAT_SELECTORS {
        if let Some(bounds) = visual.debug_bounds(sel) {
            let h = f32::from(bounds.size.height);
            assert!(
                (39.0..=41.0).contains(&h),
                "chat {sel} must stay 40px tall (flex_none) even with {MODEL_COUNT} models, got {h}"
            );
            checked_chat_rows += 1;
        }
    }
    assert!(
        checked_chat_rows >= 10,
        "expected >= 10 laid-out chat model rows, checked {checked_chat_rows}"
    );
    pickers.update(&mut visual, |p, cx| p.close(cx));
    redraw_visual(&mut visual);

    // 2. Open standalone CU session popover with 14 models -> every row must stay 40px tall.
    const CU_SELECTORS: [&str; MODEL_COUNT] = [
        "cu-model-row-0",
        "cu-model-row-1",
        "cu-model-row-2",
        "cu-model-row-3",
        "cu-model-row-4",
        "cu-model-row-5",
        "cu-model-row-6",
        "cu-model-row-7",
        "cu-model-row-8",
        "cu-model-row-9",
        "cu-model-row-10",
        "cu-model-row-11",
        "cu-model-row-12",
        "cu-model-row-13",
    ];
    let cu_btn = visual.debug_bounds("picker-computer-use").expect("CU chip");
    visual.simulate_click(cu_btn.center(), Default::default());
    redraw_visual(&mut visual);
    assert!(visual.debug_bounds("cu-session-popover").is_some());
    let mut checked_cu_rows = 0usize;
    for sel in CU_SELECTORS {
        if let Some(bounds) = visual.debug_bounds(sel) {
            let h = f32::from(bounds.size.height);
            assert!(
                (39.0..=41.0).contains(&h),
                "CU {sel} must stay 40px tall (flex_none) even with {MODEL_COUNT} models, got {h}"
            );
            checked_cu_rows += 1;
        }
    }
    assert!(
        checked_cu_rows >= 10,
        "expected >= 10 laid-out CU model rows, checked {checked_cu_rows}"
    );
}
