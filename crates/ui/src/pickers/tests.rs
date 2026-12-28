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
