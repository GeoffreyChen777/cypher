use super::*;

#[gpui::test]
fn unix_engine_directory_does_not_redirect_client_preferences(cx: &mut gpui::TestAppContext) {
    let ui = tempfile::tempdir().unwrap();
    let engine = tempfile::tempdir().unwrap();
    let ui_settings = UiSettings {
        sidebar_width: 333.,
        ..Default::default()
    };
    let engine_settings = UiSettings {
        sidebar_width: 222.,
        ..Default::default()
    };
    ui_settings.save(ui.path()).unwrap();
    engine_settings.save(engine.path()).unwrap();
    let engine_bytes = std::fs::read(UiSettings::path(engine.path())).unwrap();
    cx.update(|cx| {
        gpui_tokio::init(cx);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        crate::terminal::panel::init(cx);
        let state = cx.new(|_| AppState::new());
        state.update(cx, |state, _| state.data_dir = Some(ui.path().into()));
        let boot = EngineBootConfig {
            data_dir: engine.path().into(),
            ipc_socket: cypher_env::ipc_socket(engine.path()).unwrap(),
            edge_url: "http://127.0.0.1:1".into(),
            edge_token: None,
            org_id: None,
            workos_client_id: None,
            default_harness: cypher_proto::HarnessId::Mock,
        };
        let shell = cx.new(|cx| Shell::new(state.clone(), boot, ui.path().into(), cx));
        assert_eq!(shell.read(cx).data_dir, ui.path());
        assert_eq!(shell.read(cx).boot.data_dir, engine.path());
        assert_eq!(shell.read(cx).settings.sidebar_width, 333.);
        assert_eq!(state.read(cx).data_dir.as_deref(), Some(ui.path()));
        shell
            .read(cx)
            .settings
            .save(&shell.read(cx).data_dir)
            .unwrap();
    });
    assert_eq!(
        std::fs::read(UiSettings::path(engine.path())).unwrap(),
        engine_bytes
    );
}

#[test]
fn every_default_shortcut_binds_on_this_platform() {
    // `apply_keymap` silently falls back on an unparseable combo, so a
    // default gpui cannot parse would ship as a dead shortcut.
    for id in crate::prefs::ShortcutId::ALL {
        let combo = platform_combo(id.default_combo());
        assert!(
            Keystroke::parse(&combo).is_ok(),
            "{} default {combo:?} does not parse",
            id.label()
        );
    }
}

#[gpui::test]
fn the_files_editor_saves_on_mod_s_despite_the_sidebar_shortcut(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        apply_keymap(cx, &crate::prefs::KeymapConfig::default());
        let keystroke = Keystroke::parse(&platform_combo("mod-s")).unwrap();
        let resolve = |contexts: &[gpui::KeyContext]| {
            cx.key_bindings()
                .borrow()
                .bindings_for_input(std::slice::from_ref(&keystroke), contexts)
                .0
                .first()
                .map(|binding| binding.action().name())
        };
        let editor = [
            gpui::KeyContext::parse("Workspace").unwrap(),
            gpui::KeyContext::parse(crate::files::editor::KEY_CONTEXT).unwrap(),
        ];
        assert_eq!(
            resolve(&editor),
            Some(gpui::Action::name(&crate::files::editor::Save))
        );
        // Elsewhere the default still toggles the sidebar.
        assert_eq!(
            resolve(&[gpui::KeyContext::parse("Workspace").unwrap()]),
            Some(gpui::Action::name(&ToggleSidebar))
        );
    });
}

#[gpui::test]
fn shift_arrows_switch_workspaces_unless_the_focus_owns_them(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        apply_keymap(cx, &crate::prefs::KeymapConfig::default());
        let resolve = |keys: &str, contexts: &[&str]| -> Vec<&'static str> {
            let keystroke = Keystroke::parse(keys).unwrap();
            let contexts: Vec<gpui::KeyContext> = contexts
                .iter()
                .map(|c| gpui::KeyContext::parse(c).unwrap())
                .collect();
            cx.key_bindings()
                .borrow()
                .bindings_for_input(std::slice::from_ref(&keystroke), &contexts)
                .0
                .iter()
                .map(|binding| binding.action().name())
                .collect()
        };
        let prev = gpui::Action::name(&PrevWorkspace);
        let next = gpui::Action::name(&NextWorkspace);
        let select_up = gpui::Action::name(&crate::widgets::text_input::SelectUp);
        let select_down = gpui::Action::name(&crate::widgets::text_input::SelectDown);
        // Focus on the root, the sidebar's or the board's chrome.
        assert_eq!(resolve("shift-up", &[SHELL_KEY_CONTEXT]), [prev]);
        assert_eq!(resolve("shift-down", &[SHELL_KEY_CONTEXT]), [next]);
        // A composer selects first; only if it passes (empty) does the
        // switch run.
        assert_eq!(
            resolve("shift-up", &[SHELL_KEY_CONTEXT, "Composer"]),
            [select_up, prev]
        );
        assert_eq!(
            resolve("shift-down", &[SHELL_KEY_CONTEXT, "Composer"]),
            [select_down, next]
        );
        // The Files editor's own selection binding comes first too.
        let editor = resolve(
            "shift-up",
            &[SHELL_KEY_CONTEXT, crate::files::editor::KEY_CONTEXT],
        );
        assert_eq!(
            editor.first().copied(),
            Some(gpui::Action::name(&crate::files::editor::SelectUp))
        );
        // The terminal and palette fields keep the keys.
        assert!(resolve("shift-up", &[SHELL_KEY_CONTEXT, "Terminal"]).is_empty());
        assert!(resolve("shift-down", &[SHELL_KEY_CONTEXT, "PaletteSearch"]).is_empty());
    });
}

/// A window whose root stands in for the shell's (its key context and the
/// two workspace actions) around one chat composer input.
struct ComposerHost {
    input: Entity<crate::widgets::text_input::TextInput>,
    switched: Vec<bool>,
}

impl Render for ComposerHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context(SHELL_KEY_CONTEXT)
            .w(px(400.0))
            .on_action(cx.listener(|this, _: &NextWorkspace, _, _| this.switched.push(true)))
            .on_action(cx.listener(|this, _: &PrevWorkspace, _, _| this.switched.push(false)))
            .child(self.input.clone())
    }
}

#[gpui::test]
fn an_empty_composer_passes_shift_arrows_to_the_workspace_switch(cx: &mut gpui::TestAppContext) {
    use crate::widgets::text_input::TextInput;
    cx.update(|cx| {
        cx.set_global(Theme::dark());
        apply_keymap(cx, &crate::prefs::KeymapConfig::default());
    });
    let window = cx.open_window(gpui::size(px(500.0), px(200.0)), |_, cx| ComposerHost {
        input: cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.use_chat_style = true;
            input
        }),
        switched: Vec::new(),
    });
    let input = window.update(cx, |host, _, _| host.input.clone()).unwrap();
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
        let focus = input.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
    });
    let switched = |visual: &mut gpui::VisualTestContext| {
        window
            .update(visual, |host, _, _| host.switched.clone())
            .unwrap()
    };

    visual.simulate_keystrokes("shift-down");
    visual.simulate_keystrokes("shift-up");
    assert_eq!(switched(&mut visual), [true, false], "empty: both switch");

    // With a draft the keys select it, and nothing switches.
    input.update(&mut visual, |input, cx| input.set_text("first\nsecond", cx));
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
    });
    let caret = input.read_with(&visual, |input, _| input.selected_range.clone());
    assert!(caret.is_empty(), "the caret, nothing selected yet");
    visual.simulate_keystrokes("shift-up");
    let selected = input.read_with(&visual, |input, _| input.selected_range.clone());
    assert!(!selected.is_empty(), "Shift+↑ selected the draft");
    visual.simulate_keystrokes("shift-down");
    assert_eq!(
        switched(&mut visual),
        [true, false],
        "a draft keeps the keys"
    );
}

#[gpui::test]
fn a_settings_field_keeps_shift_arrows_even_when_empty(cx: &mut gpui::TestAppContext) {
    use crate::widgets::text_input::TextInput;
    cx.update(|cx| {
        cx.set_global(Theme::dark());
        apply_keymap(cx, &crate::prefs::KeymapConfig::default());
    });
    let window = cx.open_window(gpui::size(px(500.0), px(200.0)), |_, cx| ComposerHost {
        input: cx.new(|cx| TextInput::new("", cx)),
        switched: Vec::new(),
    });
    let input = window.update(cx, |host, _, _| host.input.clone()).unwrap();
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
        let focus = input.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
    });
    visual.simulate_keystrokes("shift-up shift-down");
    let switched = window
        .update(&mut visual, |host, _, _| host.switched.clone())
        .unwrap();
    assert!(switched.is_empty(), "not the chat composer");
}

fn test_chat(id: &str, archived: bool) -> cypher_proto::Chat {
    cypher_proto::Chat {
        id: id.into(),
        title: Some(format!("Chat {id}")),
        archived,
        created_at: Utc::now(),
        ..crate::test_fixtures::chat()
    }
}

fn test_shell(cx: &mut gpui::TestAppContext) -> (Entity<Shell>, Entity<AppState>) {
    test_shell_in(tempfile::tempdir().unwrap().keep(), cx)
}

fn test_shell_in(ui: PathBuf, cx: &mut gpui::TestAppContext) -> (Entity<Shell>, Entity<AppState>) {
    cx.update(|cx| {
        gpui_tokio::init(cx);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        crate::terminal::panel::init(cx);
        let state = cx.new(|_| AppState::new());
        let boot = EngineBootConfig {
            data_dir: ui.clone(),
            ipc_socket: cypher_env::ipc_socket(&ui).unwrap(),
            edge_url: "http://127.0.0.1:1".into(),
            edge_token: None,
            org_id: None,
            workos_client_id: None,
            default_harness: cypher_proto::HarnessId::Mock,
        };
        let shell = cx.new(|cx| Shell::new(state.clone(), boot, ui.clone(), cx));
        (shell, state)
    })
}

fn set_chats(
    state: &Entity<AppState>,
    chats: Vec<cypher_proto::Chat>,
    cx: &mut gpui::TestAppContext,
) {
    state.update(cx, |s, cx| {
        s.apply_chats(chats);
        cx.notify();
    });
    cx.run_until_parked();
}

fn tab_shape(shell: &Entity<Shell>, cx: &mut gpui::TestAppContext) -> Vec<Vec<String>> {
    shell.read_with(cx, |shell, _| {
        shell
            .workspace
            .groups_in_reading_order()
            .into_iter()
            .map(|id| {
                shell
                    .workspace
                    .group(id)
                    .unwrap()
                    .tabs()
                    .iter()
                    .map(|tab| match tab {
                        crate::workspace::TabKey::Session(id) => id.clone(),
                        crate::workspace::TabKey::NewSession(_) => "+".into(),
                    })
                    .collect()
            })
            .collect()
    })
}

#[gpui::test]
fn boot_lands_the_latest_chat_as_a_tab_and_main_follows_focus(cx: &mut gpui::TestAppContext) {
    let (shell, state) = test_shell(cx);
    assert!(!state.read_with(cx, |s, _| s.transcript_watches()));
    set_chats(
        &state,
        vec![test_chat("a", false), test_chat("b", false)],
        cx,
    );
    let landed = tab_shape(&shell, cx);
    assert_eq!(landed.len(), 1);
    assert_eq!(landed[0].len(), 1);
    let first = landed[0][0].clone();
    assert_eq!(
        state.read_with(cx, |s, _| s.selected_chat.clone()),
        Some(first.clone())
    );
    // Sidebar click: opens in the focused tile; ⌘-click splits right.
    let other = if first == "a" { "b" } else { "a" };
    shell.update(cx, |shell, cx| shell.open_chat(other.into(), cx));
    assert_eq!(
        tab_shape(&shell, cx),
        vec![vec![first.clone(), other.into()]]
    );
    assert_eq!(
        state
            .read_with(cx, |s, _| s.selected_chat.clone())
            .as_deref(),
        Some(other)
    );
    shell.update(cx, |shell, cx| {
        shell.open_chat_with(first.clone(), true, cx)
    });
    // Already open: focused where it is, never duplicated.
    assert_eq!(
        tab_shape(&shell, cx),
        vec![vec![first.clone(), other.into()]]
    );
    assert_eq!(
        state.read_with(cx, |s, _| s.selected_chat.clone()),
        Some(first.clone())
    );
    shell.update(cx, |shell, cx| shell.close_focused_tab(cx));
    assert_eq!(tab_shape(&shell, cx), vec![vec![other.to_string()]]);
    shell.update(cx, |shell, cx| {
        shell.open_chat_with(first.clone(), true, cx)
    });
    assert_eq!(
        tab_shape(&shell, cx),
        vec![vec![other.to_string()], vec![first.clone()]]
    );
    // One slot per tab, each pinned to its own session.
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.tiles.slots.len(), 2);
        for slot in shell.tiles.slots.values() {
            assert_eq!(
                slot.state.read(cx).selected_chat.as_deref(),
                slot.tab.chat_id()
            );
        }
    });
}

#[gpui::test]
fn a_canvas_becomes_its_session_and_vanished_or_archived_chats_close(
    cx: &mut gpui::TestAppContext,
) {
    let (shell, state) = test_shell(cx);
    set_chats(&state, vec![test_chat("a", false)], cx);
    shell.update(cx, |shell, cx| shell.open_new_session(cx));
    assert_eq!(
        tab_shape(&shell, cx),
        vec![vec!["a".to_string(), "+".into()]]
    );
    let canvas = shell.read_with(cx, |shell, _| shell.focused_slot().unwrap());
    // The first send selects the minted chat on the canvas's context.
    let ctx = shell.read_with(cx, |shell, _| shell.tiles.slots[&canvas].state.clone());
    ctx.update(cx, |s, cx| s.select_chat(Some("new".into()), cx));
    cx.run_until_parked();
    assert_eq!(
        tab_shape(&shell, cx),
        vec![vec!["a".to_string(), "new".into()]]
    );
    // Same slot, re-keyed in place.
    shell.read_with(cx, |shell, _| {
        assert_eq!(shell.focused_slot(), Some(canvas));
    });
    assert_eq!(
        state
            .read_with(cx, |s, _| s.selected_chat.clone())
            .as_deref(),
        Some("new")
    );
    // A tile's context moving to ANOTHER chat (a subagent child) goes
    // back to its own; the other opens as a tab.
    set_chats(
        &state,
        vec![
            test_chat("a", false),
            test_chat("new", false),
            test_chat("c", false),
        ],
        cx,
    );
    ctx.update(cx, |s, cx| s.select_chat(Some("c".into()), cx));
    cx.run_until_parked();
    assert_eq!(
        tab_shape(&shell, cx),
        vec![vec!["a".to_string(), "new".into(), "c".into()]]
    );
    assert_eq!(
        ctx.read_with(cx, |s, _| s.selected_chat.clone()).as_deref(),
        Some("new")
    );
    // Deleted elsewhere / archived: the tabs close.
    set_chats(
        &state,
        vec![test_chat("a", false), test_chat("c", true)],
        cx,
    );
    assert_eq!(tab_shape(&shell, cx), vec![vec!["a".to_string()]]);
    shell.read_with(cx, |shell, _| assert_eq!(shell.tiles.slots.len(), 1));
}

#[gpui::test]
fn background_tabs_of_deleted_chats_close_on_the_chats_frame(cx: &mut gpui::TestAppContext) {
    use crate::workspace::TabKey;
    let (shell, state) = test_shell(cx);
    // The boot landing may open either chat first: compare sorted.
    let tabs = |cx: &mut gpui::TestAppContext| {
        let mut shape = tab_shape(&shell, cx);
        shape.iter_mut().for_each(|group| group.sort());
        shape
    };
    set_chats(
        &state,
        vec![test_chat("a", false), test_chat("b", false)],
        cx,
    );
    shell.update(cx, |shell, cx| {
        shell.open_chat("a".into(), cx);
        shell.open_chat("b".into(), cx);
        shell.open_chat("a".into(), cx);
        // A fork this window just created, opened in the background.
        shell.expect_chat("fork");
        let group = shell.workspace.focused();
        shell.workspace.open_in(group, TabKey::session("fork"));
        shell.open_chat("a".into(), cx);
    });
    shell.read_with(cx, |shell, _| {
        assert!(shell.slot_for_tab(&TabKey::session("fork")).is_none());
    });
    // A notify that isn't a chats frame judges nothing missing.
    state.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(tabs(cx), vec![vec!["a", "b", "fork"]]);
    // "b" was deleted elsewhere: its background tab (with its slot)
    // closes; the fork's row just hasn't landed yet.
    set_chats(&state, vec![test_chat("a", false)], cx);
    assert_eq!(tabs(cx), vec![vec!["a", "fork"]]);
    // Listed once: no longer expected, so a later frame without it
    // closes it.
    set_chats(
        &state,
        vec![test_chat("a", false), test_chat("fork", false)],
        cx,
    );
    shell.read_with(cx, |shell, _| assert!(!shell.chat_expected("fork")));
    set_chats(&state, vec![test_chat("a", false)], cx);
    assert_eq!(tabs(cx), vec![vec!["a"]]);
}

#[gpui::test]
fn boot_restores_the_saved_layout_and_docks(cx: &mut gpui::TestAppContext) {
    use crate::workspace::{Edge, TabKey, Workspace};
    let ui = tempfile::tempdir().unwrap().keep();
    let mut saved = Workspace::new();
    let left = saved.open(TabKey::session("a"));
    saved.open(TabKey::session("x")); // deleted since
    let canvas = saved.new_session_tab();
    saved.open(canvas);
    saved.open_split(TabKey::session("b"), left, Edge::Right);
    saved.open(TabKey::session("c"));
    saved.activate(saved.focused(), 0); // "b" active and focused
    UiSettings {
        workspace: Some(saved),
        session_docks: std::collections::HashMap::from([(
            "b".to_string(),
            crate::prefs::SessionDock {
                right: Some(0.5),
                right_open: true,
                used_at: 1,
                ..Default::default()
            },
        )]),
        ..Default::default()
    }
    .save(&ui)
    .unwrap();
    let (shell, state) = test_shell_in(ui.clone(), cx);
    set_chats(
        &state,
        vec![
            test_chat("a", false),
            test_chat("b", false),
            test_chat("c", false),
            test_chat("latest", false),
        ],
        cx,
    );
    assert_eq!(
        tab_shape(&shell, cx),
        vec![vec!["a".to_string()], vec!["b".into(), "c".into()]],
        "the saved layout wins over the boot landing"
    );
    assert_eq!(
        state
            .read_with(cx, |s, _| s.selected_chat.clone())
            .as_deref(),
        Some("b"),
        "main follows the restored focus"
    );
    shell.read_with(cx, |shell, _| {
        // Slots only for what's on screen; "c" gets one when shown.
        let mut open: Vec<_> = shell
            .tiles
            .slots
            .values()
            .map(|slot| slot.tab.clone())
            .collect();
        open.sort_by_key(|tab| tab.chat_id().map(str::to_string));
        assert_eq!(open, vec![TabKey::session("a"), TabKey::session("b")]);
        let b = shell.focused_slot().unwrap();
        let slot = &shell.tiles.slots[&b];
        assert!(slot.dock.open, "b's dock was open");
        assert_eq!(slot.right_fraction, Some(0.5));
        // A session without an entry starts from the latest sizes, closed.
        let a = shell.slot_for_tab(&TabKey::session("a")).unwrap();
        assert!(!shell.tiles.slots[&a].dock.open);
        assert_eq!(shell.tiles.slots[&a].right_fraction, Some(0.5));
    });
    // Showing "c" creates its slot; the change persists.
    shell.update(cx, |shell, cx| shell.open_chat("c".into(), cx));
    let c = shell.read_with(cx, |shell, _| shell.focused_slot().unwrap());
    shell.update(cx, |shell, cx| shell.toggle_dock(c, cx));
    cx.executor()
        .advance_clock(Duration::from_millis(SAVE_DEBOUNCE_MS + 50));
    cx.run_until_parked();
    let written = UiSettings::load(&ui);
    let ws = written.workspace.expect("layout saved");
    assert_eq!(ws.focused_tab(), Some(&TabKey::session("c")));
    assert_eq!(ws.tabs().count(), 3);
    assert!(written.session_docks["c"].right_open);
}

/// Closing a session's last right-dock tab shuts the dock; closing one of
/// several leaves it open.
#[gpui::test]
fn closing_the_last_dock_tab_shuts_the_dock(cx: &mut gpui::TestAppContext) {
    use crate::markdown::artifact::ArtifactOpen;
    use crate::markdown::parser::ArtifactKind;
    use dock::DockSurface;
    let (shell, state) = test_shell(cx);
    set_chats(&state, vec![test_chat("a", false)], cx);
    shell.update(cx, |shell, cx| shell.open_chat("a".into(), cx));
    let sid = shell.read_with(cx, |shell, _| shell.focused_slot().unwrap());
    let page = |title: &str| ArtifactOpen {
        key: format!("row-{title}").into(),
        kind: ArtifactKind::Svg,
        title: title.to_string().into(),
        named: true,
        code: "<svg xmlns=\"http://www.w3.org/2000/svg\"/>".into(),
    };
    let open =
        |cx: &mut gpui::TestAppContext| shell.read_with(cx, |s, _| s.tiles.slots[&sid].dock.open);
    shell.update(cx, |shell, cx| {
        shell.open_artifact(sid, page("one"), cx);
        shell.open_artifact(sid, page("two"), cx);
    });
    let tabs = shell.read_with(cx, |s, _| s.tiles.slots[&sid].dock.surfaces.clone());
    assert_eq!(tabs.len(), 2);
    shell.update(cx, |shell, cx| shell.close_dock_surface(sid, tabs[0], cx));
    assert!(open(cx), "one tab is left");
    shell.update(cx, |shell, cx| shell.close_dock_surface(sid, tabs[1], cx));
    assert!(!open(cx), "the last tab closed shuts the dock");
    shell.read_with(cx, |s, _| {
        let slot = &s.tiles.slots[&sid];
        assert!(slot.dock.surfaces.is_empty());
        assert_eq!(slot.dock.active, DockSurface::Picker);
    });
    // Reopening lands on the picker.
    shell.update(cx, |shell, cx| shell.toggle_dock(sid, cx));
    assert!(open(cx));
}

/// A ⌘N before the first chats frame joins the restored layout instead
/// of replacing it, and the next save keeps the saved tabs.
#[gpui::test]
fn a_presync_canvas_joins_the_restored_layout(cx: &mut gpui::TestAppContext) {
    use crate::workspace::{Edge, TabKey, Workspace};
    let ui = tempfile::tempdir().unwrap().keep();
    let mut saved = Workspace::new();
    let left = saved.open(TabKey::session("a"));
    saved.open_split(TabKey::session("b"), left, Edge::Right);
    UiSettings {
        workspace: Some(saved),
        ..Default::default()
    }
    .save(&ui)
    .unwrap();
    let (shell, state) = test_shell_in(ui.clone(), cx);
    shell.update(cx, |shell, cx| shell.open_new_session(cx));
    let canvas = shell.read_with(cx, |shell, _| shell.focused_slot().unwrap());
    set_chats(
        &state,
        vec![test_chat("a", false), test_chat("b", false)],
        cx,
    );
    assert_eq!(
        tab_shape(&shell, cx),
        vec![vec!["a".to_string()], vec!["b".into(), "+".into()]]
    );
    shell.read_with(cx, |shell, _| {
        // The same canvas slot, re-keyed into the restored layout.
        assert_eq!(shell.focused_slot(), Some(canvas));
        assert!(matches!(
            shell.tiles.slots[&canvas].tab,
            TabKey::NewSession(_)
        ));
    });
    shell.update(cx, |shell, cx| shell.save_layout(cx));
    cx.executor()
        .advance_clock(Duration::from_millis(SAVE_DEBOUNCE_MS + 50));
    cx.run_until_parked();
    let ws = UiSettings::load(&ui).workspace.expect("layout saved");
    assert!(ws.contains(&TabKey::session("a")) && ws.contains(&TabKey::session("b")));
}

/// Zoomed: only the zoomed tile gets a slot; the hidden ones get theirs
/// when shown.
#[gpui::test]
fn hidden_tiles_start_no_context(cx: &mut gpui::TestAppContext) {
    use crate::workspace::{Edge, TabKey, Workspace};
    let ui = tempfile::tempdir().unwrap().keep();
    let mut saved = Workspace::new();
    let left = saved.open(TabKey::session("a"));
    let right = saved
        .open_split(TabKey::session("b"), left, Edge::Right)
        .unwrap();
    saved.toggle_zoom(right);
    UiSettings {
        workspace: Some(saved),
        ..Default::default()
    }
    .save(&ui)
    .unwrap();
    let (shell, state) = test_shell_in(ui, cx);
    set_chats(
        &state,
        vec![test_chat("a", false), test_chat("b", false)],
        cx,
    );
    shell.read_with(cx, |shell, _| {
        assert_eq!(shell.tiles.slots.len(), 1);
        assert!(shell.slot_for_tab(&TabKey::session("b")).is_some());
    });
    shell.update(cx, |shell, cx| shell.toggle_zoom_focused(cx));
    shell.read_with(cx, |shell, _| assert_eq!(shell.tiles.slots.len(), 2));
}

/// Any workspace change that takes a session off screen (here a sidebar
/// pick into its tile) closes the shared comment popup; one that hides
/// nothing leaves it.
#[gpui::test]
fn a_session_leaving_the_screen_drops_the_comment_popup(cx: &mut gpui::TestAppContext) {
    let (shell, state) = test_shell(cx);
    set_chats(
        &state,
        vec![test_chat("a", false), test_chat("b", false)],
        cx,
    );
    shell.update(cx, |shell, cx| {
        shell.open_chat("a".into(), cx);
        shell.split_focused(crate::workspace::Edge::Right, cx);
    });
    let popup = shell.read_with(cx, |shell, _| shell.comments.popup.clone());
    let offer = |cx: &mut gpui::TestAppContext| {
        popup.update(cx, |popup, cx| {
            popup.offer(
                "a".into(),
                "quote".into(),
                None,
                gpui::point(px(10.0), px(10.0)),
                crate::comment_popup::CommentOwner::next_terminal(),
                None,
                std::rc::Rc::new(|_| {}),
                None,
                cx,
            )
        });
    };
    // Focusing the other (empty) tile hides nothing.
    offer(cx);
    let groups = shell.read_with(cx, |shell, _| shell.workspace.groups_in_reading_order());
    shell.update(cx, |shell, cx| shell.focus_group(groups[0], cx));
    assert!(popup.read_with(cx, |popup, _| popup.is_active()));
    // A sidebar pick replaces "a" in its tile: "a" leaves the screen.
    shell.update(cx, |shell, cx| shell.open_chat("b".into(), cx));
    let mut first = tab_shape(&shell, cx)[0].clone();
    first.sort();
    assert_eq!(first, vec!["a".to_string(), "b".into()]);
    assert!(!popup.read_with(cx, |popup, _| popup.is_active()));
}

/// A slow (remote) canvas send outliving the pending-send overlay: while
/// its composer is still sending, a chats frame without the minted row
/// neither closes the tab nor leaves its context deselected.
#[gpui::test]
fn a_tab_stays_while_its_first_send_is_in_flight(cx: &mut gpui::TestAppContext) {
    let (shell, state) = test_shell(cx);
    set_chats(&state, vec![test_chat("a", false)], cx);
    shell.update(cx, |shell, cx| shell.open_new_session(cx));
    let sid = shell.read_with(cx, |shell, _| shell.focused_slot().unwrap());
    let (ctx, composer) = shell.read_with(cx, |shell, _| {
        let slot = &shell.tiles.slots[&sid];
        (slot.state.clone(), slot.composer.clone())
    });
    composer.update(cx, |composer, _| composer.set_sending_for_test(true));
    ctx.update(cx, |s, cx| s.select_chat(Some("new".into()), cx));
    cx.run_until_parked();
    assert_eq!(
        tab_shape(&shell, cx),
        vec![vec!["a".to_string(), "new".into()]]
    );
    // No pending-send overlay (expired): only the composer holds it.
    set_chats(&state, vec![test_chat("a", false)], cx);
    assert_eq!(
        tab_shape(&shell, cx),
        vec![vec!["a".to_string(), "new".into()]]
    );
    assert_eq!(
        ctx.read_with(cx, |s, _| s.selected_chat.clone()).as_deref(),
        Some("new")
    );
    // The send settled and the row never came: the next frame closes it.
    composer.update(cx, |composer, _| composer.set_sending_for_test(false));
    set_chats(&state, vec![test_chat("a", false)], cx);
    assert_eq!(tab_shape(&shell, cx), vec![vec!["a".to_string()]]);
}

/// Render smoke test: the Ready page with a split workspace, docks and
/// a terminal paints without panicking, and each tile measures its own
/// session area.
#[gpui::test]
fn a_split_workspace_renders(cx: &mut gpui::TestAppContext) {
    let ui = tempfile::tempdir().unwrap().keep();
    cx.update(|cx| {
        gpui_tokio::init(cx);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        crate::terminal::panel::init(cx);
    });
    let state = cx.new(|_| AppState::new());
    let boot = EngineBootConfig {
        data_dir: ui.clone(),
        ipc_socket: cypher_env::ipc_socket(&ui).unwrap(),
        edge_url: "http://127.0.0.1:1".into(),
        edge_token: None,
        org_id: None,
        workos_client_id: None,
        default_harness: cypher_proto::HarnessId::Mock,
    };
    let (shell, vcx) = cx.add_window_view({
        let state = state.clone();
        move |_, cx| Shell::new(state, boot, ui, cx)
    });
    state.update(vcx, |s, cx| {
        s.connection = ConnectionStatus::Ready;
        s.workspace_scope = Some(WorkspaceScope::Local);
        s.auth = Some(AuthState::SignedOut);
        s.apply_chats(vec![test_chat("a", false), test_chat("b", false)]);
        cx.notify();
    });
    vcx.run_until_parked();
    shell.update(vcx, |shell, cx| {
        shell.pages.setup_dismissed = true;
        // Boot landed one of them; the other splits off to the right.
        shell.open_chat_with("a".into(), true, cx);
        shell.open_chat_with("b".into(), true, cx);
        let sid = shell.focused_slot().unwrap();
        shell.toggle_dock(sid, cx);
        shell.split_focused(crate::workspace::Edge::Bottom, cx);
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let focused = shell.read_with(vcx, |shell, _| shell.focused_slot());
    assert_eq!(focused, None, "the new split is empty and focused");
    vcx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_new_session(cx);
            let sid = shell.focused_slot().unwrap();
            shell.toggle_terminal(sid, window, cx);
            shell
                .workspace
                .apply_preset(crate::workspace::Preset::Grid2x2);
            shell.workspace_changed(cx);
        });
        window.refresh();
    });
    vcx.run_until_parked();
    shell.read_with(vcx, |shell, _| {
        assert_eq!(shell.tiles.slots.len(), 3);
        let widths: Vec<f32> = shell
            .tiles
            .slots
            .values()
            .map(|slot| f32::from(slot.area.get().size.width))
            .collect();
        assert!(
            widths.iter().all(|w| *w > 0.0 && *w < 1000.0),
            "every tile measured its own area: {widths:?}"
        );
    });
}

#[test]
fn workspace_shortcuts_parse() {
    let defaults = crate::prefs::ShortcutId::ALL
        .into_iter()
        .map(|id| id.default_combo());
    for combo in defaults.chain(FOCUS_TILE_KEYS) {
        let keystroke = Keystroke::parse(&platform_combo(combo));
        assert!(keystroke.is_ok(), "{combo:?} does not parse");
    }
    assert_eq!(
        Keystroke::parse(&platform_combo("mod-\\")).unwrap().key,
        "\\"
    );
    // One tile action per key, in order.
    assert_eq!(focus_tile_action(0).name(), gpui::Action::name(&FocusTile1));
    assert_eq!(focus_tile_action(8).name(), gpui::Action::name(&FocusTile9));
}

#[test]
fn safe_avatar_url_guards_https_and_bounds() {
    let ok = SharedString::from("https://avatars.example.com/a.png");
    assert_eq!(safe_avatar_url(Some(ok.clone())), Some(ok));
    // Non-HTTPS, hostless, malformed, and oversized values never reach
    // gpui's `img` (never a local-file interpretation either).
    for bad in [
        "http://avatars.example.com/a.png",
        "file:///etc/passwd",
        "not a url",
        "https://",
        "https:///a.png",
        // Malformed ports / hosts and embedded credentials: real URL
        // parsing rejects what a prefix check would accept.
        "https://host:99999/a.png",
        "https://host:abc/a.png",
        "https://user@host/a.png",
        "https://user:pass@host/a.png",
        &format!("https://host/{}", "a".repeat(2048)),
    ] {
        assert_eq!(
            safe_avatar_url(Some(SharedString::from(bad))),
            None,
            "{bad}"
        );
    }
    assert_eq!(safe_avatar_url(None), None);
    // Exactly 2048 chars is allowed.
    let at_cap = format!("https://h/{}", "a".repeat(2048 - "https://h/".len()));
    assert!(safe_avatar_url(Some(SharedString::from(at_cap))).is_some());
}

#[test]
fn side_chat_start_error_text_is_actionable_for_unknown_method() {
    use cypher_rpc::RpcError;
    // Old engine on the hosting device: no `StartSideChat` method →
    // the message says what's wrong and what to do, not just an error.
    let unknown = Shell::side_chat_start_error_text(&RpcError::UnknownMethod(
        methods::START_SIDE_CHAT.to_string(),
    ));
    assert!(unknown.contains("newer Cypher engine"), "{unknown}");
    assert!(unknown.contains("device hosting this session"), "{unknown}");
    assert!(unknown.contains("Update that device"), "{unknown}");
    // A DIFFERENT unknown method is not the Side Chat feature gap.
    let other = Shell::side_chat_start_error_text(&RpcError::UnknownMethod("Nope".into()));
    assert_eq!(other, "Could not open Side Chat: unknown method: Nope");
    // Engine-side failures keep the generic prefix + raw error.
    assert_eq!(
        Shell::side_chat_start_error_text(&RpcError::Failed("engine exploded".into())),
        "Could not open Side Chat: engine exploded"
    );
    for generic in [
        RpcError::BadParams("bad".into()),
        RpcError::Transport("down".into()),
        RpcError::Closed,
    ] {
        assert!(
            Shell::side_chat_start_error_text(&generic).starts_with("Could not open Side Chat:"),
            "{generic}"
        );
    }
}

/// Session Fork v1: an old hosting engine answers UnknownMethod for
/// `ForkSession` — the notice must say what's wrong and how to fix it.
#[test]
fn fork_session_error_text_is_actionable_for_unknown_method() {
    use cypher_rpc::RpcError;
    let unknown =
        Shell::fork_session_error_text(&RpcError::UnknownMethod(methods::FORK_SESSION.to_string()));
    assert!(unknown.contains("newer Cypher engine"), "{unknown}");
    assert!(unknown.contains("device hosting this session"), "{unknown}");
    assert!(unknown.contains("Update that device"), "{unknown}");
    // A DIFFERENT unknown method is not the Session Fork feature gap.
    assert_eq!(
        Shell::fork_session_error_text(&RpcError::UnknownMethod("Nope".into())),
        "Could not fork: unknown method: Nope"
    );
    // Engine-side failures keep the generic prefix + raw error.
    assert_eq!(
        Shell::fork_session_error_text(&RpcError::Failed("engine exploded".into())),
        "Could not fork: engine exploded"
    );
}

/// Session Fork idempotence: the `(sourceChatId, anchorMessageId) →
/// requestId` mapping survives RPC errors / lost replies (so a retry
/// reuses the SAME target id) and is dropped on a definitive reply
/// (Created or typed Unavailable).
#[test]
fn fork_request_id_is_retained_after_errors_but_not_definitive_replies() {
    use cypher_rpc::RpcError;
    // Lost replies / transport errors: retain — the retry reuses the id.
    assert!(Shell::fork_request_id_retained(&Err(RpcError::Transport(
        "connection lost".into()
    ))));
    assert!(Shell::fork_request_id_retained(&Err(RpcError::Closed)));
    assert!(Shell::fork_request_id_retained(&Err(RpcError::Failed(
        "engine exploded".into()
    ))));
    assert!(Shell::fork_request_id_retained(&Err(
        RpcError::UnknownMethod(methods::FORK_SESSION.to_string())
    )));
    // A definitive reply (Created / typed Unavailable) drops the mapping.
    let chat = cypher_proto::Chat {
        id: "fork-x".into(),
        title: Some("Fork".into()),
        created_at: chrono::Utc::now(),
        room_gen: Some(2),
        ..crate::test_fixtures::chat()
    };
    assert!(!Shell::fork_request_id_retained(&Ok(
        cypher_proto::SessionForkResponse::Created(cypher_proto::SessionForkCreated {
            chat,
            mode: cypher_proto::SessionForkMode::EditUser,
            composer_text: None,
        })
    )));
    assert!(!Shell::fork_request_id_retained(&Ok(
        cypher_proto::SessionForkResponse::Unavailable(cypher_proto::SessionForkUnavailable {
            reason: cypher_proto::SessionForkUnavailableReason::LiveSession,
            message: "still running".into(),
        })
    )));
}

#[tokio::test]
async fn remote_shutdown_waits_for_ipc_release() {
    let dir = tempfile::tempdir().unwrap();
    let port = cypher_env::ipc_socket(dir.path()).unwrap();
    let listener = cypher_rpc::LocalListener::bind(&port).await.unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(listener);
    });

    wait_for_remote_engine_shutdown(port, dir.path(), Duration::from_secs(2))
        .await
        .unwrap();
    release.await.unwrap();
}

#[test]
fn about_check_uses_app_version_and_last_check() {
    use cypher_update::UpdateStatus;
    let status = |latest: Option<&str>, checked: bool, error: Option<&str>| UpdateStatus {
        current_version: "0.1.0".into(),
        latest_version: latest.map(str::to_string),
        update_available: latest.is_some(),
        checked_at: checked.then_some(1),
        error: error.map(str::to_string),
        relaunch_pending: false,
    };
    assert_eq!(about_check_from_status(None, "0.1.0"), AboutCheck::Idle);
    assert_eq!(
        about_check_from_status(Some(&status(None, false, None)), "0.1.0"),
        AboutCheck::Idle
    );
    assert_eq!(
        about_check_from_status(Some(&status(Some("0.1.0"), true, None)), "0.1.0"),
        AboutCheck::Current
    );
    assert_eq!(
        about_check_from_status(Some(&status(Some("0.1.1"), true, None)), "0.1.0"),
        AboutCheck::Available {
            latest: "0.1.1".into()
        }
    );
    assert!(matches!(
        about_check_from_status(Some(&status(None, false, Some("offline"))), "0.1.0"),
        AboutCheck::Failed { .. }
    ));
    assert_eq!(
        install_kind_label(&cypher_update::InstallKind::Unmanaged),
        "Development build"
    );
}

#[test]
fn update_strip_presentation() {
    use cypher_update::UpdateStatus;
    // `engine_current` = the attached daemon's compiled version (which can
    // differ from the UI process's), `app` = the version running in THIS
    // process.
    let status = |engine_current: &str, latest: Option<&str>, available: bool| UpdateStatus {
        current_version: engine_current.into(),
        latest_version: latest.map(str::to_string),
        update_available: available,
        checked_at: None,
        error: None,
        relaunch_pending: false,
    };
    // App-version source of truth: both table cases are decided against the
    // UI process's version, never the engine's `update_available` boolean.
    let mac_visible = |engine_current: &str, available: bool, latest: &str, app: &str| {
        update_strip_view(
            Some(&status(engine_current, Some(latest), available)),
            app,
            None,
            true,
            &UpdateFlow::Idle,
        )
        .is_some()
    };

    // Table: app 0.1.0 + engine 0.1.1/latest 0.1.1 → SHOW. The engine is
    // up to date (its boolean is false) but this UI process is older.
    assert!(mac_visible("0.1.1", false, "0.1.1", "0.1.0"));
    // Table: app 0.1.1 + old engine boolean true/latest 0.1.1 → HIDE. The
    // engine daemon is merely older; this UI process is already at latest.
    assert!(!mac_visible("0.1.0", true, "0.1.1", "0.1.1"));
    // Same version from either side never shows.
    assert!(!mac_visible("0.1.1", true, "0.1.1", "0.1.1"));
    assert!(!mac_visible("0.1.0", false, "0.1.1", "0.1.1"));
    // A genuinely newer release than this process still shows, whatever the
    // engine says.
    assert!(mac_visible("0.1.1", false, "0.1.2", "0.1.1"));

    // Hidden: no status, no latest, or the dismissed version.
    assert!(update_strip_view(None, "0.1.0", None, true, &UpdateFlow::Idle).is_none());
    assert!(
        update_strip_view(
            Some(&status("0.1.0", None, false)),
            "0.1.0",
            None,
            true,
            &UpdateFlow::Idle
        )
        .is_none()
    );
    assert!(
        update_strip_view(
            Some(&status("0.1.0", Some("0.1.1"), true)),
            "0.1.0",
            Some("0.1.1"),
            true,
            &UpdateFlow::Idle
        )
        .is_none()
    );
    // A newer release than the dismissed one shows again.
    assert!(
        update_strip_view(
            Some(&status("0.1.0", Some("0.1.2"), true)),
            "0.1.0",
            Some("0.1.1"),
            true,
            &UpdateFlow::Idle
        )
        .is_some()
    );

    // Advisory (non-mac) install also follows this process's version, not
    // the attached engine's boolean.
    let view = update_strip_view(
        Some(&status("0.1.1", Some("0.1.1"), false)),
        "0.1.0",
        None,
        false,
        &UpdateFlow::Idle,
    )
    .unwrap();
    assert_eq!(
        view.label,
        "Update available — v0.1.1 · run `cypher update`"
    );
    assert!(view.clickable && !view.failed);
    assert!(
        update_strip_view(
            Some(&status("0.1.0", Some("0.1.1"), true)),
            "0.1.1",
            None,
            false,
            &UpdateFlow::Idle,
        )
        .is_none()
    );

    // Mac bundle flow: Idle / Downloading / Ready / Failed labels + flags.
    let view = update_strip_view(
        Some(&status("0.1.0", Some("0.1.1"), true)),
        "0.1.0",
        None,
        true,
        &UpdateFlow::Idle,
    )
    .unwrap();
    assert_eq!(view.label, "Update available — v0.1.1");
    assert!(view.clickable && !view.failed);

    let view = update_strip_view(
        Some(&status("0.1.0", Some("0.1.1"), true)),
        "0.1.0",
        None,
        true,
        &UpdateFlow::Downloading,
    )
    .unwrap();
    assert_eq!(view.label, "Downloading v0.1.1…");
    assert!(!view.clickable && !view.failed);

    let view = update_strip_view(
        Some(&status("0.1.0", Some("0.1.1"), true)),
        "0.1.0",
        None,
        true,
        &UpdateFlow::Ready(PathBuf::from("/tmp/staged")),
    )
    .unwrap();
    assert_eq!(view.label, "Update ready — restart to apply");
    assert!(view.clickable && !view.failed);

    let view = update_strip_view(
        Some(&status("0.1.0", Some("0.1.1"), true)),
        "0.1.0",
        None,
        true,
        &UpdateFlow::Failed("checksum mismatch".into()),
    )
    .unwrap();
    assert_eq!(view.label, "Update failed: checksum mismatch");
    assert!(view.clickable && view.failed);
}

#[test]
fn pi_update_strip_presentation() {
    use cypher_engine::pi::packages::{PiPackageUpdate, PiUpdateStatus};

    let status = |pi: bool, packages: usize, applying: bool, error: Option<&str>| PiUpdateStatus {
        pi_installed: true,
        current_pi_version: Some("0.84.0".into()),
        latest_pi_version: Some("0.85.0".into()),
        pi_update_available: pi,
        package_updates: (0..packages)
            .map(|index| PiPackageUpdate {
                name: format!("plugin-{index}"),
                current_version: "1.0.0".into(),
                latest_version: "1.1.0".into(),
            })
            .collect(),
        applying,
        checked_at: None,
        error: error.map(str::to_string),
    };

    assert!(pi_update_strip_view(None, false).is_none());
    assert!(pi_update_strip_view(Some(&status(false, 0, false, None)), false).is_none());

    let pi_only = pi_update_strip_view(Some(&status(true, 0, false, None)), false).unwrap();
    assert_eq!(pi_only.label, "Pi update available — v0.85.0");
    assert!(pi_only.clickable && !pi_only.failed);

    let combined = pi_update_strip_view(Some(&status(true, 2, false, None)), false).unwrap();
    assert_eq!(combined.label, "Pi and 2 plugin updates available");

    let busy = pi_update_strip_view(Some(&status(false, 1, true, None)), false).unwrap();
    assert_eq!(busy.label, "Updating Pi and plugins…");
    assert!(!busy.clickable);

    let failed =
        pi_update_strip_view(Some(&status(false, 1, false, Some("network"))), false).unwrap();
    assert!(failed.failed && failed.clickable);
}

#[test]
fn about_runtime_line_reports_the_manual_runtime_check() {
    use cypher_engine::pi::packages::{PiPackageUpdate, PiUpdateStatus};

    let status = |pi: bool, packages: usize, applying: bool, error: Option<&str>| PiUpdateStatus {
        pi_installed: true,
        current_pi_version: Some("0.85.1".into()),
        latest_pi_version: Some("0.85.2".into()),
        pi_update_available: pi,
        package_updates: (0..packages)
            .map(|index| PiPackageUpdate {
                name: format!("plugin-{index}"),
                current_version: "1.0.0".into(),
                latest_version: "1.1.0".into(),
            })
            .collect(),
        applying,
        checked_at: None,
        error: error.map(str::to_string),
    };

    // No Runtime facts yet, or no Runtime at all: the dialog stays quiet.
    assert!(about_runtime_line(None, true).is_none());
    let missing = PiUpdateStatus {
        pi_installed: false,
        ..status(false, 0, false, None)
    };
    assert!(about_runtime_line(Some(&missing), false).is_none());

    assert_eq!(
        about_runtime_line(Some(&status(false, 0, false, None)), true).unwrap(),
        "Checking the Pi Runtime…"
    );
    assert_eq!(
        about_runtime_line(Some(&status(false, 0, false, None)), false).unwrap(),
        "Pi Runtime is up to date."
    );
    // An install found by the check outranks the checking label: it is the
    // newer, more specific truth about the same sweep.
    assert_eq!(
        about_runtime_line(Some(&status(false, 1, true, None)), true).unwrap(),
        "Updating the Pi Runtime…"
    );
    assert_eq!(
        about_runtime_line(Some(&status(false, 1, false, None)), false).unwrap(),
        "Pi Runtime update available — 1 plugin."
    );
    assert_eq!(
        about_runtime_line(Some(&status(false, 3, false, None)), false).unwrap(),
        "Pi Runtime update available — 3 plugins."
    );
    assert_eq!(
        about_runtime_line(Some(&status(true, 0, false, None)), false).unwrap(),
        "Pi Runtime update available — Pi 0.85.2"
    );
    assert_eq!(
        about_runtime_line(Some(&status(false, 0, false, Some("offline"))), false).unwrap(),
        "Pi Runtime check failed: offline"
    );
}

#[tokio::test]
async fn signed_out_synced_runtime_stops_and_reboots_local() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
            dir.path().join("session.json"),
            r#"{"refreshToken":"still-valid","user":{"id":"user_1","email":"u@example.com"},"orgId":"org_1"}"#,
        )
        .unwrap();
    let port = cypher_env::ipc_socket(dir.path()).unwrap();
    let listener = cypher_rpc::LocalListener::bind(&port).await.unwrap();
    drop(listener);
    let boot = EngineBootConfig {
        data_dir: dir.path().to_path_buf(),
        ipc_socket: port.clone(),
        edge_url: "http://127.0.0.1:1".into(),
        edge_token: None,
        org_id: None,
        workos_client_id: Some("client_test".into()),
        default_harness: cypher_proto::HarnessId::Mock,
    };
    let synced = crate::state::EngineHandle::bootstrap(boot.clone())
        .await
        .expect("saved session opens its synced profile");
    assert_eq!(synced.engine_info().workspace_scope, WorkspaceScope::Synced);

    synced
        .client()
        .call(methods::SIGN_OUT, serde_json::json!({}))
        .await
        .expect("sign out clears credentials");
    stop_synced_runtime(synced, port, dir.path())
        .await
        .expect("synced runtime drains and releases ownership");

    assert!(!dir.path().join("session.json").exists());
    let local = crate::state::EngineHandle::bootstrap(boot)
        .await
        .expect("same process can continue locally");
    assert_eq!(local.engine_info().workspace_scope, WorkspaceScope::Local);
    local.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn remote_shutdown_waits_for_engine_lock_release() {
    let dir = tempfile::tempdir().unwrap();
    let lock = InstanceLock::acquire(dir.path()).unwrap();
    let port = cypher_env::ipc_socket(dir.path()).unwrap();
    let listener = cypher_rpc::LocalListener::bind(&port).await.unwrap();
    drop(listener);
    let lock_released = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let released_by_task = lock_released.clone();
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(lock);
        released_by_task.store(true, std::sync::atomic::Ordering::SeqCst);
    });

    wait_for_remote_engine_shutdown(port, dir.path(), Duration::from_secs(2))
        .await
        .unwrap();
    assert!(lock_released.load(std::sync::atomic::Ordering::SeqCst));
    release.await.unwrap();
}

#[tokio::test]
async fn remote_shutdown_times_out_while_ipc_remains_open() {
    let dir = tempfile::tempdir().unwrap();
    let port = cypher_env::ipc_socket(dir.path()).unwrap();
    let listener = cypher_rpc::LocalListener::bind(&port).await.unwrap();

    let error = wait_for_remote_engine_shutdown(port, dir.path(), Duration::from_millis(100))
        .await
        .unwrap_err();

    assert!(error.contains("did not finish stopping"));
    drop(listener);
}

#[test]
fn account_actions_follow_the_attached_workspace_scope() {
    assert_eq!(
        account_menu_action(Some(WorkspaceScope::Local), SyncFlow::Idle),
        Some(AccountMenuAction::EnableSync)
    );
    assert_eq!(
        account_menu_action(Some(WorkspaceScope::Synced), SyncFlow::Idle),
        Some(AccountMenuAction::SignOut)
    );
    assert_eq!(
        account_menu_action(Some(WorkspaceScope::Development), SyncFlow::Idle),
        None
    );
}

#[test]
fn local_sign_in_offers_the_in_place_switch() {
    let signed_in = AuthState::SignedIn {
        user: cypher_proto::UserProfile {
            id: "user-1".into(),
            email: "user@example.com".into(),
            name: None,
            avatar_url: None,
        },
        org_id: Some("org-1".into()),
    };

    assert_eq!(
        sync_flow_after_auth(
            SyncFlow::Enabling,
            Some(WorkspaceScope::Local),
            Some(&signed_in),
        ),
        SyncFlow::SwitchOffer { notice_open: true }
    );
    assert_eq!(
        sync_flow_after_auth(
            SyncFlow::Idle,
            Some(WorkspaceScope::Local),
            Some(&signed_in),
        ),
        SyncFlow::SwitchOffer { notice_open: true },
        "another viewport derives the pending switch from AuthStatus"
    );
    assert_eq!(
        sync_flow_after_auth(
            SyncFlow::SwitchOffer { notice_open: false },
            Some(WorkspaceScope::Local),
            Some(&signed_in),
        ),
        SyncFlow::SwitchOffer { notice_open: false },
        "shared auth updates do not reopen a postponed wizard"
    );
    assert_eq!(
        sync_flow_after_auth(
            SyncFlow::RestartPending { notice_open: false },
            Some(WorkspaceScope::Local),
            Some(&signed_in),
        ),
        SyncFlow::RestartPending { notice_open: false },
        "the quit fallback survives shared auth updates too"
    );
    assert_eq!(
        account_menu_action(
            Some(WorkspaceScope::Local),
            SyncFlow::SwitchOffer { notice_open: false },
        ),
        Some(AccountMenuAction::RestartPending)
    );
    for notice_open in [true, false] {
        assert_eq!(
            sync_flow_after_auth(
                SyncFlow::SwitchOffer { notice_open },
                Some(WorkspaceScope::Local),
                Some(&AuthState::SignedOut),
            ),
            SyncFlow::Idle,
            "revoked credentials cancel the pending switch"
        );
    }
}

#[test]
fn import_summary_errors_are_a_failure_not_a_success() {
    // Clean summary → done with counts.
    let clean = serde_json::json!({
        "kind": "summary", "importedChats": 2, "skippedChats": 1, "errors": []
    });
    assert_eq!(import_summary_outcome(&clean), Ok((2, 1)));

    // Any error means the wizard must NOT say "all set" — partial
    // migrations surface as an explicit failure with the first cause.
    let partial = serde_json::json!({
        "kind": "summary", "importedChats": 1, "skippedChats": 0,
        "errors": ["chat c2: journal copy failed"]
    });
    let message = import_summary_outcome(&partial).expect_err("errors must fail");
    assert!(message.contains("journal copy failed"), "{message}");
    assert!(message.contains("1 imported"), "{message}");

    let many = serde_json::json!({
        "kind": "summary", "importedChats": 0, "skippedChats": 0,
        "errors": ["a", "b", "c"]
    });
    let message = import_summary_outcome(&many).expect_err("errors must fail");
    assert!(message.contains("3 failures"), "{message}");

    // A summary missing the errors field entirely (older engine) is
    // treated as clean rather than failing every import.
    let legacy = serde_json::json!({ "kind": "summary", "importedChats": 4 });
    assert_eq!(import_summary_outcome(&legacy), Ok((4, 0)));
}

#[test]
fn spaces_only_local_work_still_gets_the_import_offer() {
    assert_eq!(local_work_phrase(0, 0), None, "nothing to bring");
    assert_eq!(local_work_phrase(2, 0).as_deref(), Some("the 2 sessions"));
    assert_eq!(
        local_work_phrase(0, 1).as_deref(),
        Some("the 1 project"),
        "a projects-only profile must be offered the import, not a bare switch"
    );
    assert_eq!(
        local_work_phrase(1, 2).as_deref(),
        Some("the 1 session and 2 projects")
    );
}

#[test]
fn dismissed_import_failure_stays_reachable_on_a_synced_runtime() {
    let signed_in = AuthState::SignedIn {
        user: cypher_proto::UserProfile {
            id: "user-1".into(),
            email: "user@example.com".into(),
            name: None,
            avatar_url: None,
        },
        org_id: Some("org-1".into()),
    };

    // "Later" postpones the failure notice; it must not evaporate.
    let dismissed = SyncFlow::ImportFailed { notice_open: false };
    assert_eq!(
        sync_flow_after_auth(dismissed, Some(WorkspaceScope::Synced), Some(&signed_in)),
        dismissed,
        "a postponed import failure survives auth/scope updates"
    );

    // …and the account menu on the SYNCED runtime still exposes the
    // re-entry point. This is the whole point: after the switch there is
    // no local runtime left to re-derive an offer from, so this menu row
    // is the only path back to the retry dialog.
    assert_eq!(
        account_menu_action(Some(WorkspaceScope::Synced), dismissed),
        Some(AccountMenuAction::RestartPending),
        "retry must remain reachable after dismissal"
    );
    assert_eq!(
        account_menu_action(
            Some(WorkspaceScope::Synced),
            SyncFlow::ImportFailed { notice_open: true },
        ),
        Some(AccountMenuAction::RestartPending)
    );

    // Resolving the failure restores the normal synced menu.
    assert_eq!(
        account_menu_action(Some(WorkspaceScope::Synced), SyncFlow::Idle),
        Some(AccountMenuAction::SignOut)
    );
}

#[test]
fn switch_lifecycle_survives_the_runtime_replacement_window() {
    let signed_in = AuthState::SignedIn {
        user: cypher_proto::UserProfile {
            id: "user-1".into(),
            email: "user@example.com".into(),
            name: None,
            avatar_url: None,
        },
        org_id: Some("org-1".into()),
    };
    for flow in [
        SyncFlow::Switching { import: true },
        SyncFlow::Importing { done: 1, total: 3 },
        SyncFlow::ImportDone {
            imported: 3,
            skipped: 0,
        },
        SyncFlow::ImportFailed { notice_open: true },
        SyncFlow::ImportFailed { notice_open: false },
    ] {
        // Local (before the stop), detached (mid-replacement), and synced
        // (replacement runtime up): the driver owns these states — auth
        // and scope edges must never reset them.
        assert_eq!(
            sync_flow_after_auth(flow, Some(WorkspaceScope::Local), Some(&signed_in)),
            flow
        );
        assert_eq!(sync_flow_after_auth(flow, None, None), flow);
        assert_eq!(
            sync_flow_after_auth(flow, Some(WorkspaceScope::Synced), Some(&signed_in)),
            flow
        );
    }
}

#[test]
fn synced_sign_out_blocks_every_viewport_and_cannot_switch_accounts() {
    let signed_in_as_another_user = AuthState::SignedIn {
        user: cypher_proto::UserProfile {
            id: "user-2".into(),
            email: "other@example.com".into(),
            name: None,
            avatar_url: None,
        },
        org_id: Some("org-2".into()),
    };

    assert_eq!(
        sync_flow_after_auth(
            SyncFlow::SigningOut,
            Some(WorkspaceScope::Synced),
            Some(&AuthState::SignedOut),
        ),
        SyncFlow::SignedOutRestartRequired,
        "the viewport that requested sign-out is blocked by AuthStatus"
    );
    assert_eq!(
        sync_flow_after_auth(
            SyncFlow::Idle,
            Some(WorkspaceScope::Synced),
            Some(&AuthState::SignedOut),
        ),
        SyncFlow::SignedOutRestartRequired,
        "another viewport observing the same runtime is also blocked"
    );
    assert_eq!(
        sync_flow_after_auth(
            SyncFlow::SignedOutRestartRequired,
            Some(WorkspaceScope::Synced),
            Some(&signed_in_as_another_user),
        ),
        SyncFlow::SignedOutRestartRequired,
        "new credentials cannot reopen the previous account's store"
    );
}

#[test]
fn titlebar_cluster_matches_cypher_window_controls() {
    // The cluster clears the traffic lights by 14px (open: lights 14..74 →
    // 88, zeron window-controls.tsx; collapsed: 21..81 → 95), and reclaims
    // the inset when fullscreen hides them.
    assert_eq!(
        titlebar_cluster_start(false, TRAFFIC_LIGHT_INSET_OPEN),
        88.0
    );
    assert_eq!(
        titlebar_cluster_start(false, TRAFFIC_LIGHT_INSET_COLLAPSED),
        95.0
    );
    assert_eq!(titlebar_cluster_start(true, TRAFFIC_LIGHT_INSET_OPEN), 12.0);
}

#[test]
fn collapsed_chrome_controls_share_the_tab_strip_center_line() {
    // Tabs: a 40px header in a card inset 8px → centre 28. Collapsed, the
    // 14px traffic lights sit at {21,21} (centre 28, square in the corner)
    // and the cluster centres on the same line; open, both centre on 21.
    assert_eq!(CHROME_CENTER_Y, 28.0);
    assert_eq!(TRAFFIC_LIGHT_INSET_COLLAPSED, 21.0);
    assert_eq!(
        chrome_center_y(TRAFFIC_LIGHT_INSET_COLLAPSED),
        CHROME_CENTER_Y
    );
    assert_eq!(chrome_center_y(TRAFFIC_LIGHT_INSET_OPEN), 21.0);
}

#[test]
fn windows_caption_controls_reserve_titlebar_space() {
    assert_eq!(titlebar_right_padding(true, 16.0), 124.0);
    assert_eq!(titlebar_right_padding(false, 16.0), 16.0);
}

#[test]
fn cluster_buttons_start_per_platform() {
    // Linux: buttons at 10..86.
    assert_eq!(
        cluster_buttons_start(false, false, TRAFFIC_LIGHT_INSET_OPEN),
        10.0
    );
    assert_eq!(CLUSTER_BUTTONS_WIDTH, 76.0);
    // macOS: buttons start at the traffic-light cluster start…
    assert_eq!(
        cluster_buttons_start(true, false, TRAFFIC_LIGHT_INSET_OPEN),
        88.0
    );
    // …and reclaim the inset in fullscreen (starts at 12).
    assert_eq!(
        cluster_buttons_start(true, true, TRAFFIC_LIGHT_INSET_OPEN),
        12.0
    );
}

// ---- sidebar resort FLIP diff ----

fn keys(list: &[(&str, f32)]) -> Vec<(String, f32)> {
    list.iter().map(|(k, h)| (k.to_string(), *h)).collect()
}

#[test]
fn resort_offsets_empty_when_order_unchanged() {
    let order = keys(&[("a", 29.0), ("b", 29.0), ("c", 45.0)]);
    assert!(resort_offsets(&order, &order, 2.0).is_empty());
}

#[test]
fn resort_offsets_activity_moves_row_to_top() {
    // c (bottom, y=62) jumps to top: c glides down-from-above? No — c's
    // old y is 62, new y is 0 → starts +62 below… offset = old - new = +62,
    // painted at +62 decaying to 0 (a glide UP into place). a and b shift
    // down by c's height + gap (31).
    let old = keys(&[("a", 29.0), ("b", 29.0), ("c", 29.0)]);
    let new = keys(&[("c", 29.0), ("a", 29.0), ("b", 29.0)]);
    let offsets = resort_offsets(&old, &new, 2.0);
    assert_eq!(offsets.get("c"), Some(&62.0));
    assert_eq!(offsets.get("a"), Some(&-31.0));
    assert_eq!(offsets.get("b"), Some(&-31.0));
}

#[test]
fn resort_offsets_respect_heights_and_gap() {
    // Tall row (45px) swaps with a short one (29px).
    let old = keys(&[("tall", 45.0), ("short", 29.0)]);
    let new = keys(&[("short", 29.0), ("tall", 45.0)]);
    let offsets = resort_offsets(&old, &new, 2.0);
    // short: old y 47 → new y 0; tall: old y 0 → new y 31.
    assert_eq!(offsets.get("short"), Some(&47.0));
    assert_eq!(offsets.get("tall"), Some(&-31.0));
}

#[test]
fn resort_offsets_ignore_added_and_removed_keys() {
    let old = keys(&[("a", 29.0), ("gone", 29.0), ("b", 29.0)]);
    let new = keys(&[("new", 29.0), ("a", 29.0), ("b", 29.0)]);
    let offsets = resort_offsets(&old, &new, 2.0);
    // "new" has no old position (fades in instead); "gone" just goes.
    assert!(!offsets.contains_key("new"));
    assert!(!offsets.contains_key("gone"));
    // a: old 0 → new 31 (pushed down by the insert); b: 62 → 62 (gone's
    // slot replaced by "new" of equal height — no move, no entry).
    assert_eq!(offsets.get("a"), Some(&-31.0));
    assert_eq!(offsets.get("b"), None);
}

#[test]
fn resort_glide_spec_matches_original() {
    // 260ms cubic-bezier(0.22, 1, 0.36, 1).
    assert_eq!(RESORT.duration_ms, 260);
    assert_eq!(RESORT.curve, motion::EASE_RESORT);
}

// ---- navigation history (titlebar back/forward) ----

fn chat(id: &str) -> NavEntry {
    NavEntry::Chat(id.to_string())
}

#[test]
fn settings_navigation_groups_are_disjoint_and_complete() {
    let listed = SettingsSection::NAV_GROUPS
        .iter()
        .flat_map(|(_, sections)| sections.iter().copied())
        .collect::<Vec<_>>();
    assert_eq!(listed.len(), SettingsSection::ALL.len());
    for section in SettingsSection::ALL {
        assert_eq!(
            listed.iter().filter(|s| **s == section).count(),
            1,
            "{section:?}"
        );
    }
    assert_eq!(
        SettingsSection::HOST_SETTINGS,
        [
            SettingsSection::Providers,
            SettingsSection::Permissions,
            SettingsSection::ComputerUse,
            SettingsSection::Behavior,
            SettingsSection::Workflows,
            SettingsSection::Integrations,
        ]
    );
    assert_eq!(
        SettingsSection::APP_SETTINGS,
        [
            SettingsSection::Appearance,
            SettingsSection::Notifications,
            SettingsSection::Shortcuts,
        ]
    );
    assert_eq!(
        SettingsSection::ACCOUNT_SETTINGS,
        [
            SettingsSection::AccountDevices,
            SettingsSection::Encryption,
            SettingsSection::Memory,
            SettingsSection::Archived,
        ]
    );
}

#[test]
fn nav_history_starts_with_nothing_to_walk() {
    let nav = NavHistory::new(chat(""));
    assert!(!nav.can_back());
    assert!(!nav.can_forward());
    assert_eq!(*nav.current(), chat(""));
}

#[test]
fn nav_push_then_back_and_forward() {
    let mut nav = NavHistory::new(chat("a"));
    nav.push(chat("b"));
    nav.push(NavEntry::Settings(SettingsSection::AccountDevices));
    assert!(nav.can_back());
    assert!(!nav.can_forward());

    // Back walks toward the oldest entry without dropping anything.
    assert_eq!(
        nav.back(),
        Some(chat("b")),
        "back lands on the previous route"
    );
    assert_eq!(nav.back(), Some(chat("a")));
    assert!(!nav.can_back());
    assert!(nav.can_forward());
    assert_eq!(nav.back(), None, "past the oldest entry is a no-op");

    // Forward retraces the same path.
    assert_eq!(nav.forward(), Some(chat("b")));
    assert_eq!(
        nav.forward(),
        Some(NavEntry::Settings(SettingsSection::AccountDevices))
    );
    assert!(!nav.can_forward());
    assert_eq!(nav.forward(), None);
}

#[test]
fn nav_push_dedups_the_current_route() {
    let mut nav = NavHistory::new(chat("a"));
    nav.push(chat("a"));
    nav.push(chat("a"));
    assert_eq!(nav.len(), 1, "re-selecting the current route never stacks");
    nav.push(NavEntry::Settings(SettingsSection::Providers));
    nav.push(NavEntry::Settings(SettingsSection::Providers));
    assert_eq!(nav.len(), 2);
}

#[test]
fn nav_canvas_push_from_a_chat_is_one_entry_and_dedups_on_repeat() {
    // `open_new_session` / `land_in_space` push the empty canvas route
    // explicitly; `on_state_changed` follows with the same entry after
    // the chat clears. Both must land as ONE entry (the push dedups),
    // and a second `+` while already on the canvas must not stack either.
    let mut nav = NavHistory::new(chat("a"));
    nav.push(chat("")); // open_new_session: chat "a" → canvas
    nav.push(chat("")); // on_state_changed after select_chat(None)
    nav.push(chat("")); // another `+` on the canvas
    assert_eq!(nav.len(), 2, "canvas push dedups against itself");
    assert_eq!(*nav.current(), chat(""));
    assert_eq!(nav.back(), Some(chat("a")), "Back returns to the session");

    // Already on the canvas: pushing the canvas is a strict no-op.
    let mut again = NavHistory::new(chat(""));
    again.push(chat(""));
    assert_eq!(again.len(), 1);
    assert!(!again.can_back());
}

#[test]
fn nav_push_truncates_the_forward_branch() {
    // a → b → c, back to a, then push d: the b/c branch is gone (browser
    // semantics — zeron's memory history PUSH truncates entries ahead).
    let mut nav = NavHistory::new(chat("a"));
    nav.push(chat("b"));
    nav.push(chat("c"));
    nav.back();
    nav.back();
    assert_eq!(*nav.current(), chat("a"));
    assert!(nav.can_forward());
    nav.push(chat("d"));
    assert!(!nav.can_forward(), "the old branch is unreachable");
    assert_eq!(nav.len(), 2);
    assert_eq!(nav.back(), Some(chat("a")));
    assert_eq!(nav.forward(), Some(chat("d")));
}

#[test]
fn nav_replace_swaps_in_place() {
    // The boot auto-select replaces the untouched canvas entry, so Back
    // stays disabled after landing in the last-used chat.
    let mut nav = NavHistory::new(chat(""));
    nav.replace(chat("boot"));
    assert_eq!(nav.len(), 1);
    assert_eq!(*nav.current(), chat("boot"));
    assert!(!nav.can_back());
}

#[test]
fn nav_settings_sections_are_distinct_entries() {
    let mut nav = NavHistory::new(chat("a"));
    nav.push(NavEntry::Settings(SettingsSection::AccountDevices));
    nav.push(NavEntry::Settings(SettingsSection::Shortcuts));
    assert_eq!(nav.len(), 3, "section changes are navigations");
    assert_eq!(
        nav.back(),
        Some(NavEntry::Settings(SettingsSection::AccountDevices))
    );
    assert_eq!(nav.back(), Some(chat("a")));
}

// ---- Botboard (docs/design/agent-bots.md §13.1) ----

pub(super) fn test_bot(id: &str) -> cypher_proto::Bot {
    cypher_proto::Bot {
        id: id.into(),
        name: id.to_uppercase(),
        icon: None,
        color: None,
        host_device_id: "dev".into(),
        chat_id: format!("{id}-chat"),
        instructions: None,
        scope: Default::default(),
        capabilities: Default::default(),
        paused: false,
        created_at: Utc::now(),
        plans: Default::default(),
        session_choice: Default::default(),
        topics: Default::default(),
        bot_room_id: None,
        migrated_at: None,
    }
}

fn test_bot_chat(bot_id: &str) -> cypher_proto::Chat {
    cypher_proto::Chat {
        bot: Some(cypher_proto::BotChat::owner(bot_id)),
        ..test_chat(&format!("{bot_id}-chat"), false)
    }
}

fn set_bots(state: &Entity<AppState>, bots: &[&str], cx: &mut gpui::TestAppContext) {
    state.update(cx, |s, cx| {
        s.apply_bots(bots.iter().map(|id| test_bot(id)).collect());
        cx.notify();
    });
    cx.run_until_parked();
}

fn mode(shell: &Entity<Shell>, cx: &mut gpui::TestAppContext) -> crate::prefs::WindowMode {
    shell.read_with(cx, |shell, _| shell.settings.window_mode)
}

fn board_chat(shell: &Entity<Shell>, cx: &mut gpui::TestAppContext) -> Option<String> {
    shell.read_with(cx, |shell, _| shell.board_chat().map(str::to_string))
}

#[gpui::test]
fn a_bot_chat_opens_on_the_botboard_and_the_tabs_wait(cx: &mut gpui::TestAppContext) {
    use crate::prefs::WindowMode;
    let (shell, state) = test_shell(cx);
    set_bots(&state, &["bob"], cx);
    set_chats(
        &state,
        vec![
            test_chat("a", false),
            test_chat("b", false),
            test_bot_chat("bob"),
        ],
        cx,
    );
    shell.update(cx, |shell, cx| shell.open_chat("b".into(), cx));
    let tabs = tab_shape(&shell, cx);
    assert!(tabs.iter().flatten().all(|tab| tab != "bob-chat"));
    assert_eq!(mode(&shell, cx), WindowMode::Projects);
    assert_eq!(board_chat(&shell, cx), None, "no board slot until it shows");

    // Opening the bot's chat (its menu, a notification, a jump) shows it on
    // the Botboard; the tab layout is left as it was.
    shell.update(cx, |shell, cx| shell.open_chat("bob-chat".into(), cx));
    assert_eq!(mode(&shell, cx), WindowMode::Botboard);
    assert_eq!(board_chat(&shell, cx).as_deref(), Some("bob-chat"));
    assert_eq!(tab_shape(&shell, cx), tabs);
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.settings.botboard_bot.as_deref(), Some("bob"));
        assert_eq!(shell.focused_slot(), shell.board.slot);
        let slot = &shell.tiles.slots[&shell.board.slot.unwrap()];
        assert_eq!(
            slot.state.read(cx).selected_chat.as_deref(),
            Some("bob-chat")
        );
    });
    assert_eq!(
        state
            .read_with(cx, |s, _| s.selected_chat.clone())
            .as_deref(),
        Some("bob-chat"),
        "main follows the conversation in front"
    );
    // So the window reports the workspace's chat as the one on screen, and
    // the Edge holds that chat's phone pushes back while it is in front.
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.viewed_chat(cx).as_deref(), Some("bob-chat"));
    });

    // Any other session goes back to Projects mode, layout intact.
    shell.update(cx, |shell, cx| shell.open_chat("b".into(), cx));
    assert_eq!(mode(&shell, cx), WindowMode::Projects);
    assert_eq!(tab_shape(&shell, cx), tabs);
    assert_eq!(
        state
            .read_with(cx, |s, _| s.selected_chat.clone())
            .as_deref(),
        Some("b")
    );
    // Tile verbs are Projects-mode only; the logo brings the bot back.
    shell.update(cx, |shell, cx| {
        shell.set_window_mode(WindowMode::Botboard, cx);
        shell.split_focused(crate::workspace::Edge::Right, cx);
        shell.close_focused_tab(cx);
    });
    assert_eq!(tab_shape(&shell, cx), tabs);
    assert_eq!(board_chat(&shell, cx).as_deref(), Some("bob-chat"));
    // Back from the board lands on the tab it sat over.
    shell.update(cx, |shell, cx| shell.navigate_back(cx));
    assert_eq!(mode(&shell, cx), WindowMode::Projects);
    assert_eq!(
        state
            .read_with(cx, |s, _| s.selected_chat.clone())
            .as_deref(),
        Some("b")
    );
}

#[gpui::test]
fn a_restored_layout_drops_its_bot_tabs(cx: &mut gpui::TestAppContext) {
    use crate::workspace::{TabKey, Workspace};
    let ui = tempfile::tempdir().unwrap().keep();
    let mut saved = Workspace::new();
    saved.open(TabKey::session("a"));
    saved.open(TabKey::session("bob-chat"));
    UiSettings {
        workspace: Some(saved),
        ..Default::default()
    }
    .save(&ui)
    .unwrap();
    let (shell, state) = test_shell_in(ui, cx);
    set_bots(&state, &["bob"], cx);
    set_chats(
        &state,
        vec![test_chat("a", false), test_bot_chat("bob")],
        cx,
    );
    assert_eq!(tab_shape(&shell, cx), vec![vec!["a".to_string()]]);
    // …and lands on the Botboard with that bot.
    assert_eq!(mode(&shell, cx), crate::prefs::WindowMode::Botboard);
    assert_eq!(board_chat(&shell, cx).as_deref(), Some("bob-chat"));
}

#[gpui::test]
fn a_saved_botboard_survives_the_boot_landing(cx: &mut gpui::TestAppContext) {
    use crate::prefs::WindowMode;
    let ui = tempfile::tempdir().unwrap().keep();
    UiSettings {
        window_mode: WindowMode::Botboard,
        botboard_bot: Some("bob".into()),
        ..Default::default()
    }
    .save(&ui)
    .unwrap();
    let (shell, state) = test_shell_in(ui, cx);
    set_bots(&state, &["bob"], cx);
    // No sessions: the landing opens a canvas in Projects mode's layout,
    // which waits behind the board.
    set_chats(&state, vec![test_bot_chat("bob")], cx);
    assert_eq!(mode(&shell, cx), WindowMode::Botboard);
    assert_eq!(board_chat(&shell, cx).as_deref(), Some("bob-chat"));
    shell.read_with(cx, |shell, _| {
        assert!(
            shell
                .workspace
                .tabs()
                .any(|tab| matches!(tab, crate::workspace::TabKey::NewSession(_)))
        );
    });
}

#[gpui::test]
fn the_botboard_survives_its_bot_being_deleted(cx: &mut gpui::TestAppContext) {
    use crate::prefs::WindowMode;
    let ui = tempfile::tempdir().unwrap().keep();
    UiSettings {
        window_mode: WindowMode::Botboard,
        botboard_bot: Some("ann".into()),
        ..Default::default()
    }
    .save(&ui)
    .unwrap();
    let (shell, state) = test_shell_in(ui, cx);
    set_chats(
        &state,
        vec![
            test_chat("a", false),
            test_bot_chat("bob"),
            test_bot_chat("ann"),
        ],
        cx,
    );
    // Nothing moves before the bots frame.
    shell.read_with(cx, |shell, _| {
        assert_eq!(shell.settings.botboard_bot.as_deref(), Some("ann"));
        assert!(shell.board.slot.is_none());
    });
    set_bots(&state, &["bob", "ann"], cx);
    assert_eq!(board_chat(&shell, cx).as_deref(), Some("ann-chat"));
    // Deleting the current bot moves to another one…
    set_bots(&state, &["bob"], cx);
    set_chats(
        &state,
        vec![test_chat("a", false), test_bot_chat("bob")],
        cx,
    );
    assert_eq!(board_chat(&shell, cx).as_deref(), Some("bob-chat"));
    assert_eq!(
        shell.read_with(cx, |shell, _| shell.settings.botboard_bot.clone()),
        Some("bob".into())
    );
    // …and the last one leaves the empty state, still on the Botboard.
    set_bots(&state, &[], cx);
    set_chats(&state, vec![test_chat("a", false)], cx);
    assert_eq!(board_chat(&shell, cx), None);
    assert_eq!(mode(&shell, cx), WindowMode::Botboard);
    shell.read_with(cx, |shell, _| {
        assert_eq!(shell.settings.botboard_bot, None);
        assert_eq!(shell.focused_slot(), None);
    });
}

#[gpui::test]
fn the_detail_panel_opens_replaces_and_closes(cx: &mut gpui::TestAppContext) {
    use crate::prefs::WindowMode;
    use bots::PanelItem;
    let (shell, state) = test_shell(cx);
    set_bots(&state, &["bob", "ann"], cx);
    set_chats(
        &state,
        vec![
            test_chat("a", false),
            test_bot_chat("bob"),
            test_bot_chat("ann"),
        ],
        cx,
    );
    let panel = |cx: &mut gpui::TestAppContext| shell.read_with(cx, |s, _| s.board.panel.clone());
    shell.update(cx, |shell, cx| {
        shell.open_bot("bob", cx);
        shell.open_panel(PanelItem::Activity, cx);
    });
    assert_eq!(panel(cx), Some(PanelItem::Activity));
    // Another row replaces it; the open row again closes it.
    let project = PanelItem::Project("sp".into());
    shell.update(cx, |shell, cx| shell.open_panel(project.clone(), cx));
    assert_eq!(panel(cx), Some(project.clone()));
    shell.update(cx, |shell, cx| shell.open_panel(project.clone(), cx));
    assert_eq!(panel(cx), None);
    // Esc closes it, unless a bot dialog over it takes the key.
    shell.update(cx, |shell, cx| {
        shell.open_panel(PanelItem::Activity, cx);
        shell.dialogs.delete_bot = Some("bob".into());
        assert!(!shell.close_panel_on_escape(cx));
        shell.dialogs.delete_bot = None;
        assert!(shell.close_panel_on_escape(cx));
        assert!(!shell.close_panel_on_escape(cx), "nothing left to close");
    });
    assert_eq!(panel(cx), None);
    // Switching bots shuts it at once; so does Projects mode for Esc.
    shell.update(cx, |shell, cx| {
        shell.open_panel(PanelItem::Activity, cx);
        shell.open_bot("ann", cx);
    });
    assert_eq!(panel(cx), None);
    shell.update(cx, |shell, cx| {
        shell.open_panel(PanelItem::Activity, cx);
        shell.set_window_mode(WindowMode::Projects, cx);
        assert!(!shell.close_panel_on_escape(cx), "the board is not shown");
    });
}

#[gpui::test]
fn the_needs_you_panel_shuts_once_its_last_item_is_decided(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    use cypher_proto::{ApprovalState, BotApproval};
    let (shell, state) = test_shell(cx);
    set_bots(&state, &["bob"], cx);
    set_chats(&state, vec![test_bot_chat("bob")], cx);
    let approval = |id: &str| BotApproval {
        id: id.into(),
        bot_id: "bob".into(),
        thread_chat_id: "t".into(),
        work_id: None,
        action: "Start a session".into(),
        reason: "It read a peer's answer".into(),
        created_at: 0,
        state: ApprovalState::Pending,
        decision: None,
    };
    let set_approvals = |ids: &[&str], cx: &mut gpui::TestAppContext| {
        let approvals = ids.iter().map(|id| approval(id)).collect();
        state.update(cx, |s, cx| {
            s.apply_bot_records(cypher_proto::BotRecords {
                approvals,
                ..Default::default()
            });
            cx.notify();
        });
        cx.run_until_parked();
    };
    let panel = |cx: &mut gpui::TestAppContext| shell.read_with(cx, |s, _| s.board.panel.clone());
    let decide = |id: &str, cx: &mut gpui::TestAppContext| {
        let params = serde_json::json!({
            "op": "resolveBotApproval",
            "approvalId": id,
            "approve": true,
        });
        shell.update(cx, |shell, cx| shell.decide_need(params, cx));
    };
    set_approvals(&["a", "b"], cx);
    shell.update(cx, |shell, cx| {
        shell.open_bot("bob", cx);
        shell.open_panel(PanelItem::NeedsYou, cx);
    });
    // A decision with more left keeps the page open…
    decide("a", cx);
    set_approvals(&["b"], cx);
    assert_eq!(panel(cx), Some(PanelItem::NeedsYou));
    // …and the last one shuts it once it lands, not when it is sent.
    decide("b", cx);
    assert_eq!(panel(cx), Some(PanelItem::NeedsYou));
    set_approvals(&[], cx);
    assert_eq!(panel(cx), None);
    // Emptied without a decision here (another device), it stays open.
    set_approvals(&["c"], cx);
    shell.update(cx, |shell, cx| shell.open_panel(PanelItem::NeedsYou, cx));
    set_approvals(&[], cx);
    assert_eq!(panel(cx), Some(PanelItem::NeedsYou));
    // A decision made before the owner moved to another item is forgotten.
    set_approvals(&["d"], cx);
    decide("d", cx);
    shell.update(cx, |shell, cx| {
        shell.open_panel(PanelItem::Activity, cx);
        shell.open_panel(PanelItem::NeedsYou, cx);
    });
    set_approvals(&[], cx);
    assert_eq!(panel(cx), Some(PanelItem::NeedsYou));
}

/// A routine's session and the question it asks, for the Needs you tests:
/// the routine's standing thread `t1` and its last run, which `outcome`
/// says how it went.
fn routine_asking(
    state: &Entity<AppState>,
    outcome: cypher_proto::RunOutcome,
    cx: &mut gpui::TestAppContext,
) {
    let mut thread = test_chat("t1", false);
    thread.bot = Some(cypher_proto::BotChat::thread(
        "bob",
        cypher_proto::BotOrigin::Routine,
        cypher_proto::BotThread::Routine {
            routine_id: "r".into(),
        },
    ));
    set_chats(state, vec![test_bot_chat("bob"), thread], cx);
    let mut routine = crate::test_fixtures::bot_routine("r", "bob");
    routine.thread_chat_id = Some("t1".into());
    routine.last_run = Some(cypher_proto::RunRecord {
        at: 1,
        ended_at: None,
        outcome,
        summary: None,
        chat_id: Some("t1".into()),
        manual: false,
    });
    state.update(cx, |s, cx| {
        s.apply_bot_records(cypher_proto::BotRecords {
            routines: vec![routine],
            ..Default::default()
        });
        cx.notify();
    });
    cx.run_until_parked();
}

/// The routine thread's row: asking `request` (a question, or the blocked
/// goal's `goal:<id>` ask), or asking nothing.
fn routine_row(
    state: &Entity<AppState>,
    asking: Option<cypher_proto::SessionAsk>,
    cx: &mut gpui::TestAppContext,
) {
    let row = cypher_proto::Session {
        chat_id: "t1".into(),
        status: cypher_proto::SessionStatus::Idle,
        updated_at: Utc::now(),
        asking,
        ..crate::test_fixtures::session()
    };
    state.update(cx, |s, cx| {
        s.apply_sessions(vec![row]);
        cx.notify();
    });
    cx.run_until_parked();
}

fn question_ask(request: &str) -> cypher_proto::SessionAsk {
    serde_json::from_value(serde_json::json!({"requestId": request, "askedAt": 1})).unwrap()
}

/// commands.md §16 (1): a blocked goal stays in Needs you after its
/// routine's run ended, until it is answered or cleared; so does a
/// question, however the run went.
#[gpui::test]
fn a_routine_goal_blocked_after_its_run_ended_stays_in_needs_you(cx: &mut gpui::TestAppContext) {
    let (_shell, state) = test_shell(cx);
    set_bots(&state, &["bob"], cx);
    let count = |cx: &mut gpui::TestAppContext| {
        state.read_with(cx, |s, _| bots::needs_you_count(s, Utc::now()))
    };
    for outcome in [
        cypher_proto::RunOutcome::Done,
        cypher_proto::RunOutcome::Failed,
        cypher_proto::RunOutcome::Running,
    ] {
        routine_asking(&state, outcome, cx);
        // The row as the host writes it for a blocked goal (`for_goal`).
        let goal: cypher_proto::SessionAsk = serde_json::from_value(serde_json::json!({
            "requestId": "goal:g1", "askedAt": 1,
            "goal": {"goalId": "g1", "objective": "Tidy the inbox", "reason": "Which folder?"},
        }))
        .unwrap();
        routine_row(&state, Some(goal), cx);
        assert_eq!(count(cx), 1, "{outcome:?}: the blocked goal is listed");
        // Answered or cleared: the host drops the ask, the item leaves.
        routine_row(&state, None, cx);
        assert_eq!(count(cx), 0, "{outcome:?}: settled");
        routine_row(&state, Some(question_ask("r1")), cx);
        assert_eq!(count(cx), 1, "{outcome:?}: a question too");
    }
}

/// commands.md §16 (4): answering a question's stage on the Needs you page
/// does not shut it: the session's next stage arrives as a new item a
/// moment later and takes its place. Once the last stage is answered and
/// nothing more comes within the grace, the panel slides shut.
#[gpui::test]
fn the_needs_you_panel_waits_for_a_questions_next_stage(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    let (shell, state) = test_shell(cx);
    set_bots(&state, &["bob"], cx);
    routine_asking(&state, cypher_proto::RunOutcome::Running, cx);
    routine_row(&state, Some(question_ask("stage-1")), cx);
    let panel = |cx: &mut gpui::TestAppContext| shell.read_with(cx, |s, _| s.board.panel.clone());
    shell.update(cx, |shell, cx| {
        shell.open_bot("bob", cx);
        shell.open_panel(PanelItem::NeedsYou, cx);
    });
    let grace = bots::needs_follow_up_grace();
    // Stage 1 answered; it lands (the row asks nothing for a moment)…
    shell.update(cx, |shell, _| shell.note_question_answered());
    routine_row(&state, None, cx);
    assert_eq!(
        panel(cx),
        Some(PanelItem::NeedsYou),
        "held for the next stage"
    );
    // …and stage 2 arrives before the grace is over.
    cx.executor().advance_clock(grace / 2);
    routine_row(&state, Some(question_ask("stage-2")), cx);
    cx.executor().advance_clock(grace);
    cx.run_until_parked();
    assert_eq!(panel(cx), Some(PanelItem::NeedsYou), "on stage 2");
    // The last stage answered: nothing more comes, the panel shuts after
    // the grace, not before.
    shell.update(cx, |shell, _| shell.note_question_answered());
    routine_row(&state, None, cx);
    cx.executor().advance_clock(grace / 2);
    cx.run_until_parked();
    assert_eq!(panel(cx), Some(PanelItem::NeedsYou));
    cx.executor().advance_clock(grace);
    cx.run_until_parked();
    assert_eq!(panel(cx), None, "shut once nothing followed");
    // A record's decision still shuts it when it lands (no grace).
}

/// A plan whose row was cut (docs/design/plan-body.md §5): its page
/// watches the workspace chat's body, shows the preview with one
/// "Loading the full plan…" line until a body of the row's rev arrives
/// (a stale one is ignored), and lets the owner approve meanwhile. A row
/// without revs reads as before and watches nothing.
#[gpui::test]
fn a_cut_plans_page_shows_the_preview_until_its_body_arrives(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    use cypher_proto::{BotWork, PlanBody, StepState, TextSource, WorkBodies, WorkState, WorkStep};
    let ui = tempfile::tempdir().unwrap().keep();
    cx.update(|cx| {
        gpui_tokio::init(cx);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        crate::terminal::panel::init(cx);
        // The panel stands at its width at once, so its buttons are where
        // a click lands.
        cx.set_reduce_motion(true);
    });
    UiSettings {
        window_mode: crate::prefs::WindowMode::Botboard,
        botboard_bot: Some("bob".into()),
        ..Default::default()
    }
    .save(&ui)
    .unwrap();
    let state = cx.new(|_| AppState::new());
    let boot = EngineBootConfig {
        data_dir: ui.clone(),
        ipc_socket: cypher_env::ipc_socket(&ui).unwrap(),
        edge_url: "http://127.0.0.1:1".into(),
        edge_token: None,
        org_id: None,
        workos_client_id: None,
        default_harness: cypher_proto::HarnessId::Mock,
    };
    let (shell, vcx) = cx.add_window_view({
        let state = state.clone();
        move |_, cx| Shell::new(state, boot, ui, cx)
    });

    let body = PlanBody::new(
        "Rewrite the billing exports, every one of them.".into(),
        [("1".to_string(), "Rewrite each export by hand.".to_string())].into(),
        0,
    );
    let plan = |id: &str, rev: Option<String>| BotWork {
        steered: Vec::new(),
        id: id.into(),
        bot_id: "bob".into(),
        kind: cypher_proto::WorkKind::Orchestrate,
        context_entry_id: None,
        worktree: None,
        title: "Billing exports".into(),
        instruction: "Rewrite the billing exports, every…".into(),
        summary: None,
        steps: vec![WorkStep {
            id: "1".into(),
            title: "Rewrite".into(),
            project: None,
            detail: Some("Rewrite each export…".into()),
            state: StepState::Pending,
            sessions: vec![],
            note: None,
            started_at: None,
            ended_at: None,
            session_choice: Default::default(),
        }],
        state: WorkState::Proposed,
        chat_id: "bob-chat".into(),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: 0,
        started_at: None,
        ended_at: None,
        result: None,
        decision: None,
        stop_requested_at: None,
        notify: false,
        time_limit_minutes: None,
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: rev,
        result_rev: None,
        level: None,
        proposed_level: None,
        level_quote: None,
        applied_level: None,
        last_seen_at: None,
    };
    state.update(vcx, |s, cx| {
        s.connection = ConnectionStatus::Ready;
        s.workspace_scope = Some(WorkspaceScope::Local);
        s.auth = Some(AuthState::SignedOut);
        s.apply_bots(vec![test_bot("bob")]);
        s.apply_chats(vec![test_chat("a", false), test_bot_chat("bob")]);
        s.apply_bot_records(cypher_proto::BotRecords {
            work: vec![plan("cut", Some(body.rev.clone())), plan("whole", None)],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    let draw = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    };
    let text = |vcx: &mut gpui::VisualTestContext, id: &str| {
        shell.read_with(vcx, |shell, cx| {
            let work = shell
                .state
                .read(cx)
                .bot_records
                .work
                .iter()
                .find(|w| w.id == id)
                .cloned()
                .unwrap();
            shell.plan_text(&work)
        })
    };
    shell.update(vcx, |shell, cx| {
        shell.pages.setup_dismissed = true;
        shell.open_bot("bob", cx);
        shell.open_panel(PanelItem::WorkItem("cut".into()), cx);
    });
    draw(vcx);

    // The page watches the workspace chat's body (no engine here, so no
    // stream yet) and shows the preview, marked, with the loading line.
    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.plan_body_watch()),
        Some(("cut".into(), "bob-chat".into(), false))
    );
    assert_eq!(text(vcx, "cut").plan, TextSource::Preview);
    assert!(
        vcx.debug_bounds("bot-work-loading").is_some(),
        "the loading line"
    );

    // Approve does not wait for the body: a click sends the decision (here
    // it finds no engine, so the sidebar says so).
    let approve = vcx.debug_bounds("bot-plan-approve").expect("Approve");
    vcx.simulate_click(approve.center(), gpui::Modifiers::none());
    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.sidebar.notice.clone()),
        Some("Engine not connected".into()),
        "Approve ran while the full plan was loading"
    );

    // A body of another rev is ignored.
    let mut stale = body.clone();
    stale.rev = "0000000000000000".into();
    shell.update(vcx, |shell, cx| {
        shell.apply_plan_body(
            "cut",
            WorkBodies {
                plan: Some(stale),
                result: None,
            },
            cx,
        )
    });
    draw(vcx);
    assert_eq!(text(vcx, "cut").plan, TextSource::Preview);
    assert!(vcx.debug_bounds("bot-work-loading").is_some());

    // The row's body arrives: the full text, and the line goes.
    shell.update(vcx, |shell, cx| {
        shell.apply_plan_body(
            "cut",
            WorkBodies {
                plan: Some(body.clone()),
                result: None,
            },
            cx,
        )
    });
    draw(vcx);
    let full = text(vcx, "cut");
    assert_eq!(full.plan, TextSource::Body);
    assert_eq!(full.detail(0), Some("Rewrite each export by hand."));
    assert!(vcx.debug_bounds("bot-work-loading").is_none());
    assert!(vcx.debug_bounds("bot-plan-approve").is_some());

    // A row without revs reads as it is, and nothing is watched.
    shell.update(vcx, |shell, cx| {
        shell.open_panel(PanelItem::WorkItem("whole".into()), cx)
    });
    draw(vcx);
    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.plan_body_watch()),
        None
    );
    let whole = text(vcx, "whole");
    assert_eq!(whole.plan, TextSource::Row);
    assert_eq!(whole.detail(0), Some("Rewrite each export…"));
    assert!(vcx.debug_bounds("bot-work-loading").is_none());
    assert!(vcx.debug_bounds("bot-plan-approve").is_some());
}

#[test]
fn header_buttons_follow_the_mode() {
    use crate::prefs::WindowMode;
    use spaces::{HeaderAdd, header_buttons};
    let projects = header_buttons(false, WindowMode::Projects);
    assert!(projects.view && projects.quick_chat && projects.account);
    assert_eq!(projects.add, Some(HeaderAdd::Project));
    let board = header_buttons(false, WindowMode::Botboard);
    assert!(!board.view && !board.quick_chat && board.account);
    assert_eq!(board.add, Some(HeaderAdd::Bot));
    for mode in [WindowMode::Projects, WindowMode::Botboard] {
        let window = header_buttons(true, mode);
        assert!(!window.view && !window.quick_chat && !window.account);
        assert_eq!(window.add, None, "a project window has no Botboard");
    }
}

#[test]
fn needs_you_counts_bots_waiting_on_their_owner() {
    let now = Utc::now();
    let mut state = AppState::new();
    state.apply_bots(vec![test_bot("bob"), test_bot("ann"), test_bot("cat")]);
    state.apply_chats(vec![
        test_bot_chat("bob"),
        test_bot_chat("ann"),
        test_bot_chat("cat"),
        test_chat("plain", false),
    ]);
    let session = |chat: &str, status| cypher_proto::Session {
        chat_id: chat.into(),
        status,
        updated_at: now,
        ..crate::test_fixtures::session()
    };
    use cypher_proto::SessionStatus;
    state.apply_sessions(vec![
        session("bob-chat", SessionStatus::AwaitingInput),
        session("ann-chat", SessionStatus::Working),
        // Only bots' conversations count.
        session("plain", SessionStatus::AwaitingInput),
    ]);
    assert_eq!(bots::needs_you_count(&state, now), 1);
    state.apply_sessions(vec![
        session("bob-chat", SessionStatus::AwaitingInput),
        session("cat-chat", SessionStatus::AwaitingInput),
    ]);
    assert_eq!(bots::needs_you_count(&state, now), 2);
    state.apply_sessions(Vec::new());
    assert_eq!(bots::needs_you_count(&state, now), 0);
}

#[test]
fn needs_you_counts_records_and_worker_questions_across_bots() {
    use cypher_proto::{
        ApprovalState, BotApproval, BotWork, SessionStatus, StepState, WorkState, WorkStep,
    };
    let now = Utc::now();
    let mut state = AppState::new();
    state.apply_bots(vec![test_bot("bob"), test_bot("ann")]);
    state.apply_chats(vec![
        test_bot_chat("bob"),
        test_bot_chat("ann"),
        test_chat("worker", false),
        test_chat("plain", false),
    ]);
    let work = |id: &str, bot: &str, state: WorkState, sessions: Vec<String>| BotWork {
        steered: Vec::new(),
        id: id.into(),
        bot_id: bot.into(),
        kind: cypher_proto::WorkKind::Orchestrate,
        context_entry_id: None,
        worktree: None,
        title: id.into(),
        instruction: String::new(),
        summary: None,
        steps: vec![WorkStep {
            id: "1".into(),
            title: "Run the tests".into(),
            project: None,
            detail: None,
            state: StepState::Running,
            sessions,
            note: None,
            started_at: None,
            ended_at: None,
            session_choice: Default::default(),
        }],
        state,
        chat_id: format!("{bot}-chat"),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: 0,
        started_at: None,
        ended_at: None,
        result: None,
        decision: None,
        stop_requested_at: None,
        notify: false,
        time_limit_minutes: None,
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        level: None,
        proposed_level: None,
        level_quote: None,
        applied_level: None,
        last_seen_at: None,
    };
    let records = cypher_proto::BotRecords {
        work: vec![
            work("plan", "bob", WorkState::Proposed, vec![]),
            work("run", "ann", WorkState::Running, vec!["worker".into()]),
        ],
        approvals: vec![BotApproval {
            id: "a".into(),
            bot_id: "bob".into(),
            thread_chat_id: "t".into(),
            work_id: None,
            action: "Start a session".into(),
            reason: "It read a peer's answer".into(),
            created_at: 0,
            state: ApprovalState::Pending,
            decision: None,
        }],
        ..Default::default()
    };
    state.apply_bot_records(records);
    let bob = state.bots.iter().find(|b| b.id == "bob").cloned();
    let ann = state.bots.iter().find(|b| b.id == "ann").cloned();
    let (bob, ann) = (bob.expect("bob"), ann.expect("ann"));
    assert_eq!(
        bots::bot_needs(&state, &bob, now).len(),
        2,
        "plan + approval"
    );
    assert!(bots::bot_needs(&state, &ann, now).is_empty());
    assert_eq!(bots::needs_you_count(&state, now), 2);
    // A worker asking, and Bob's own conversation asking, both count.
    let session = |chat: &str| cypher_proto::Session {
        chat_id: chat.into(),
        status: SessionStatus::AwaitingInput,
        updated_at: now,
        ..crate::test_fixtures::session()
    };
    state.apply_sessions(vec![
        session("worker"),
        session("bob-chat"),
        session("plain"),
    ]);
    assert_eq!(
        bots::bot_needs(&state, &bob, now).first(),
        Some(&bots::Need::Chat),
        "the bot's own question leads"
    );
    assert_eq!(bots::bot_needs(&state, &ann, now).len(), 1);
    assert_eq!(bots::needs_you_count(&state, now), 4);
    // Sessions a bot started say so; others don't.
    assert_eq!(
        bots::started_by_mark(&state, "worker").as_deref(),
        Some("by ANN")
    );
    assert_eq!(bots::started_by_mark(&state, "plain"), None);
}

/// docs/design/e2e-chats.md §3.5 on the desktop: a receive-only device
/// without the key is a `DeviceKey` item on every workspace's Needs you card,
/// on a device that may allow it, until allowed or put off.
#[test]
fn a_receive_only_device_waits_on_every_workspaces_needs_you() {
    use cypher_proto::{DeviceKeyState, DeviceKeyStatus, EncryptionState};
    let now = Utc::now();
    let mut state = AppState::new();
    state.apply_bots(vec![test_bot("bob"), test_bot("ann")]);
    state.apply_chats(vec![test_bot_chat("bob"), test_bot_chat("ann")]);
    let device = |id: &str, state| DeviceKeyStatus {
        device_id: id.into(),
        name: Some(id.to_uppercase()),
        state,
        seen_at: None,
        blocks_default: false,
        is_self: false,
    };
    let encryption = EncryptionState {
        switch: "manual".into(),
        member: true,
        key_held: true,
        published_version: 1,
        synced: true,
        devices: vec![
            device("mac", DeviceKeyState::CanRead),
            device("ci-box", DeviceKeyState::ReceiveOnly),
            device("phone", DeviceKeyState::WaitingForKey),
        ],
        ..Default::default()
    };
    state.apply_encryption(encryption.clone());
    for bot in state.bots.clone() {
        assert_eq!(
            bots::bot_needs(&state, &bot, now),
            vec![bots::Need::DeviceKey("ci-box".into())],
            "{}",
            bot.id
        );
    }
    // Not now puts it off; a receive-only device can't allow it at all.
    state.device_keys_put_off.insert("ci-box".into());
    assert_eq!(bots::needs_you_count(&state, now), 0);
    state.device_keys_put_off.clear();
    state.apply_encryption(EncryptionState {
        member: false,
        ..encryption
    });
    assert_eq!(bots::needs_you_count(&state, now), 0);
}

/// docs/design/plan-asks.md on the desktop: a plan's question reaches Needs
/// you, the logo count and the Dock badge on one rule, whatever the step
/// session's row age, from a subagent's child chat, from a session the plan
/// steered, and on an offline device (shown as waiting for it); an archived
/// chat has ended. The shared vectors cover the rule itself.
#[test]
fn plan_questions_reach_needs_you_on_the_shared_rule() {
    use cypher_proto::{SessionStatus, StepState, WorkState, WorkStep};
    let now = Utc::now();
    let mut state = AppState::new();
    state.local_device_id = Some("dev".into());
    state.apply_bots(vec![test_bot("ann")]);
    let child_of = |id: &str, parent: &str| {
        let mut chat = test_chat(id, false);
        chat.child = Some(cypher_proto::ChildChat {
            parent_chat_id: parent.into(),
            parent_run_id: format!("run-{id}"),
            agent: "planner".into(),
            task: "Plan".into(),
            mode: cypher_proto::SubagentRunMode::Async,
            tool_call_id: None,
            profile: cypher_proto::ChildAgentProfile {
                read_only: false,
                system_prompt: String::new(),
                tools: vec![],
                model: None,
                thinking: None,
            },
        });
        chat
    };
    let started = |id: &str| {
        let mut chat = test_chat(id, false);
        chat.started_by = Some(cypher_proto::ChatStartedBy {
            bot_id: "ann".into(),
            work_id: Some("run".into()),
        });
        chat.last_message_at = Some(now);
        chat
    };
    let mut remote = started("remote");
    remote.device_id = "mini".into();
    state.apply_chats(vec![
        test_bot_chat("ann"),
        started("stale"),
        started("parent"),
        child_of("kid", "parent"),
        remote,
        test_chat("steered", false),
        test_chat("ended", true),
    ]);
    state.apply_devices(vec![cypher_proto::Device {
        id: "mini".into(),
        name: "Mac mini".into(),
        platform: "macos".into(),
        last_seen_at: Some(now - chrono::Duration::minutes(10)),
        created_at: None,
        version: None,
    }]);
    let mut work = crate::test_fixtures::bot_work("run", "ann");
    work.state = WorkState::Running;
    work.steps = vec![WorkStep {
        id: "1".into(),
        title: "Step".into(),
        project: None,
        detail: None,
        state: StepState::Running,
        sessions: vec![
            "stale".into(),
            "parent".into(),
            "remote".into(),
            "ended".into(),
        ],
        note: None,
        started_at: None,
        ended_at: None,
        session_choice: Default::default(),
    }];
    work.steered = vec!["steered".into()];
    state.apply_bot_records(cypher_proto::BotRecords {
        work: vec![work],
        ..Default::default()
    });
    let ask = |id: &str| cypher_proto::SessionAsk {
        request_id: format!("r-{id}"),
        asked_at: 0,
        permission: None,
        tone: None,
        asked_by: None,
        from_chat_id: None,
        goal: None,
    };
    let row =
        |chat: &str, device: &str, status, age_min: i64, asking: bool| cypher_proto::Session {
            chat_id: chat.into(),
            device_id: device.into(),
            status,
            updated_at: now - chrono::Duration::minutes(age_min),
            asking: asking.then(|| ask(chat)),
            ..crate::test_fixtures::session()
        };
    state.apply_sessions(vec![
        // (d′/e1) its row is 40 minutes old, Idle, the question still open.
        row("stale", "dev", SessionStatus::Idle, 40, true),
        // (c) only the subagent's child chat asks.
        row("parent", "dev", SessionStatus::Idle, 5, false),
        row("kid", "dev", SessionStatus::AwaitingInput, 0, true),
        // (f) its device went offline with the question open.
        row("remote", "mini", SessionStatus::AwaitingInput, 30, true),
        // (g) a session the plan steered.
        row("steered", "dev", SessionStatus::AwaitingInput, 0, true),
        // An archived chat asks nothing.
        row("ended", "dev", SessionStatus::Idle, 1, true),
    ]);
    let ann = state.bots[0].clone();
    let asked: Vec<String> = bots::bot_needs(&state, &ann, now)
        .into_iter()
        .filter_map(|need| match need {
            bots::Need::Record(cypher_proto::NeedsYou::Asking { chat_id, .. }) => Some(chat_id),
            _ => None,
        })
        .collect();
    assert_eq!(asked, ["stale", "parent", "remote", "steered"]);
    assert_eq!(bots::needs_you_count(&state, now), 4);
    let q = |id: &str| state.plan_question(id, now).expect(id);
    assert_eq!(
        q("parent").chat_id,
        "kid",
        "the card reads the child's question"
    );
    assert!(!q("parent").offline);
    assert!(q("remote").offline, "waiting for its device");
    assert!(state.plan_question("ended", now).is_none());
    // The Dock badge: the workspace's sessions that ask and are unseen,
    // the child's question counted on its session (the steered one is an
    // ordinary session and was seen).
    assert_eq!(state.attention_count(now), 3);
}

// ---- The workspace chat's dock (docs/features/files.md "Workspace chats") ----

use crate::shell::bots::PanelItem;
use crate::shell::session::SlotId;

/// A windowed shell on the Botboard showing workspace "bob", whose chat
/// runs in its folder and is granted projects "api" and "web" (as the
/// engine lists them); returns the board slot.
fn workspace_board(
    cx: &mut gpui::TestAppContext,
) -> (Entity<Shell>, &mut gpui::VisualTestContext, SlotId) {
    let ui = tempfile::tempdir().unwrap().keep();
    workspace_board_in(ui, cx)
}

/// [`workspace_board`] over the UI data in `ui`.
fn workspace_board_in(
    ui: PathBuf,
    cx: &mut gpui::TestAppContext,
) -> (Entity<Shell>, &mut gpui::VisualTestContext, SlotId) {
    let (shell, vcx) = windowed_board(ui, &["bob"], cx);
    let sid = shell.read_with(vcx, |shell, _| shell.board.slot.unwrap());
    let root = |space: Option<&str>, name: &str, path: &str| cypher_proto::ChatFileRoot {
        space_id: space.map(str::to_owned),
        grant_id: None,
        read_only: false,
        name: name.into(),
        path: path.into(),
        checkout_id: space.map(|id| format!("co-{id}")),
    };
    let slot_state = shell.read_with(vcx, |shell, _| shell.tiles.slots[&sid].state.clone());
    slot_state.update(vcx, |s, cx| {
        assert_eq!(s.file_roots(), crate::state::FileRoots::Loading);
        s.set_file_roots_for_test(vec![
            root(None, "BOB", "/data/bots/bob"),
            root(Some("api"), "api", "/src/api"),
            root(Some("web"), "web", "/src/web"),
        ]);
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    (shell, vcx, sid)
}

/// A windowed shell on the Botboard with workspaces `bots` (each chat in
/// its folder) and session "a", showing the first workspace.
fn windowed_board<'a>(
    ui: PathBuf,
    bots: &[&str],
    cx: &'a mut gpui::TestAppContext,
) -> (Entity<Shell>, &'a mut gpui::VisualTestContext) {
    cx.update(|cx| {
        gpui_tokio::init(cx);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        crate::terminal::panel::init(cx);
    });
    let state = cx.new(|_| AppState::new());
    let boot = EngineBootConfig {
        data_dir: ui.clone(),
        ipc_socket: cypher_env::ipc_socket(&ui).unwrap(),
        edge_url: "http://127.0.0.1:1".into(),
        edge_token: None,
        org_id: None,
        workos_client_id: None,
        default_harness: cypher_proto::HarnessId::Mock,
    };
    let (shell, vcx) = cx.add_window_view({
        let state = state.clone();
        move |_, cx| Shell::new(state, boot, ui, cx)
    });
    state.update(vcx, |s, cx| {
        s.connection = ConnectionStatus::Ready;
        s.workspace_scope = Some(WorkspaceScope::Local);
        s.auth = Some(AuthState::SignedOut);
        s.local_device_id = Some("dev".into());
        s.apply_bots(bots.iter().map(|id| test_bot(id)).collect());
        s.apply_chats(
            std::iter::once(test_chat("a", false))
                .chain(bots.iter().map(|id| cypher_proto::Chat {
                    cwd: Some(format!("/data/bots/{id}")),
                    ..test_bot_chat(id)
                }))
                .collect(),
        );
        cx.notify();
    });
    vcx.run_until_parked();
    let first = format!("{}-chat", bots[0]);
    shell.update(vcx, |shell, cx| {
        shell.pages.setup_dismissed = true;
        shell.open_chat(first, cx);
    });
    vcx.run_until_parked();
    (shell, vcx)
}

fn board_side(
    shell: &Entity<Shell>,
    sid: SlotId,
    cx: &mut gpui::VisualTestContext,
) -> (bool, bool) {
    shell.read_with(cx, |shell, _| {
        (
            shell.tiles.slots[&sid].dock.open,
            shell.board.panel.is_some(),
        )
    })
}

fn open_link(shell: &Entity<Shell>, sid: SlotId, url: &str, cx: &mut gpui::VisualTestContext) {
    let link = crate::files::links::parse(url).unwrap();
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.open_file_link(sid, link, window, cx));
    });
    cx.run_until_parked();
}

fn shown_root(
    shell: &Entity<Shell>,
    sid: SlotId,
    cx: &mut gpui::VisualTestContext,
) -> Option<String> {
    shell.read_with(cx, |shell, cx| {
        crate::files::context_for(shell.tiles.slots[&sid].state.read(cx))
            .unwrap()
            .root_space_id
    })
}

#[gpui::test]
fn the_workspace_chat_has_a_dock_and_a_terminal(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, sid) = workspace_board(cx);
    shell.read_with(vcx, |shell, cx| {
        assert!(!shell.slot_is_hidden_bot_thread(sid, cx));
        let slot = &shell.tiles.slots[&sid];
        assert!(shell.files_available(slot, cx));
        assert!(
            shell.slot_git_detected(slot, cx),
            "its projects are checkouts"
        );
    });
    shell.update(vcx, |shell, cx| shell.toggle_dock(sid, cx));
    assert_eq!(board_side(&shell, sid, vcx), (true, false));
    vcx.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.toggle_terminal(sid, window, cx));
    });
    shell.read_with(vcx, |shell, _| {
        assert!(shell.tiles.slots[&sid].terminal_open);
    });
    // The board renders its chat with the rail and the open docks.
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
}

#[gpui::test]
fn the_dock_and_the_detail_panel_take_turns_on_the_right(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, sid) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    state.update(vcx, |s, cx| {
        s.apply_bot_records(cypher_proto::BotRecords {
            work: vec![parallel_work(
                "w1",
                "bob-chat",
                "Plan one",
                cypher_proto::WorkState::Done,
                Some(1_000),
                Some(1_000),
            )],
            ..Default::default()
        });
        cx.notify();
    });
    shell.update(vcx, |shell, cx| shell.open_panel(PanelItem::NeedsYou, cx));
    assert_eq!(board_side(&shell, sid, vcx), (false, true));
    // The dock opening shuts the panel…
    shell.update(vcx, |shell, cx| shell.toggle_dock(sid, cx));
    assert_eq!(board_side(&shell, sid, vcx), (true, false));
    // …and a right-column companion panel opening shuts the dock.
    shell.update(vcx, |shell, cx| {
        shell.open_panel(PanelItem::WorkItem("w1".into()), cx)
    });
    assert_eq!(board_side(&shell, sid, vcx), (false, true));
    // The rail's side panel button: shut what is open, then reopen it.
    shell.update(vcx, |shell, cx| shell.toggle_board_side(sid, cx));
    assert_eq!(board_side(&shell, sid, vcx), (false, false));
    shell.update(vcx, |shell, cx| shell.toggle_board_side(sid, cx));
    assert_eq!(board_side(&shell, sid, vcx), (false, true));
    shell.read_with(vcx, |shell, _| {
        assert_eq!(shell.board.panel, Some(PanelItem::WorkItem("w1".into())));
    });
    // A file reference opens Files in the dock, and the panel shuts.
    open_link(&shell, sid, "/src/web/app/page.tsx:12", vcx);
    assert_eq!(board_side(&shell, sid, vcx), (true, false));
    // The button shuts the dock, and brings the dock (with its Files tab)
    // back.
    shell.update(vcx, |shell, cx| shell.toggle_board_side(sid, cx));
    assert_eq!(board_side(&shell, sid, vcx), (false, false));
    shell.update(vcx, |shell, cx| shell.toggle_board_side(sid, cx));
    assert_eq!(board_side(&shell, sid, vcx), (true, false));
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
}

#[gpui::test]
fn a_reference_opens_in_the_root_it_resolves_in(cx: &mut gpui::TestAppContext) {
    use dock::DockSurface;
    let (shell, vcx, sid) = workspace_board(cx);
    // Nothing opened yet: Files shows the first granted project.
    assert_eq!(shown_root(&shell, sid, vcx).as_deref(), Some("api"));
    // An absolute path inside a project opens there, and Files and Git
    // follow that project from then on.
    open_link(&shell, sid, "/src/web/app/page.tsx:12", vcx);
    assert_eq!(shown_root(&shell, sid, vcx).as_deref(), Some("web"));
    shell.read_with(vcx, |shell, cx| {
        let slot = &shell.tiles.slots[&sid];
        assert!(slot.dock.open);
        assert!(matches!(slot.dock.active, DockSurface::Files(_)));
        let state = slot.state.read(cx);
        let git = state.git_chat_row().unwrap();
        assert_eq!(git.cwd.as_deref(), Some("/src/web"));
        assert_eq!(git.checkout_id.as_deref(), Some("co-web"));
    });
    // Inside the workspace's own folder: that folder.
    open_link(&shell, sid, "/data/bots/bob/notes.md", vcx);
    assert_eq!(shown_root(&shell, sid, vcx), None);
    // Git stays on a checkout (the folder is none).
    shell.read_with(vcx, |shell, cx| {
        let state = shell.tiles.slots[&sid].state.read(cx);
        assert_eq!(
            state.git_chat_row().unwrap().cwd.as_deref(),
            Some("/src/api")
        );
    });
    // Outside every root: never in Files; the pick stays.
    open_link(&shell, sid, "/src/website/a.rs", vcx);
    open_link(&shell, sid, "/no/such/folder/hosts", vcx);
    assert_eq!(shown_root(&shell, sid, vcx), None);
    let files_tabs = shell.read_with(vcx, |shell, _| shell.tiles.slots[&sid].files.len());
    assert_eq!(files_tabs, 1, "one Files tab, reused");
    // A relative path tries the workspace's folder first (with no engine
    // to ask, it opens there).
    open_link(&shell, sid, "/src/api/lib.rs", vcx);
    assert_eq!(shown_root(&shell, sid, vcx).as_deref(), Some("api"));
    open_link(&shell, sid, "src/lib.rs", vcx);
    assert_eq!(shown_root(&shell, sid, vcx), None);
}

#[gpui::test]
fn a_read_only_grant_link_opens_without_changing_the_writable_root_picker(
    cx: &mut gpui::TestAppContext,
) {
    use dock::DockSurface;
    let (shell, vcx, sid) = workspace_board(cx);
    let slot_state = shell.read_with(vcx, |shell, _| shell.tiles.slots[&sid].state.clone());
    slot_state.update(vcx, |s, cx| {
        let mut list = s.all_file_roots().unwrap().to_vec();
        list.push(cypher_proto::ChatFileRoot {
            space_id: None,
            grant_id: Some("grant-tmp".into()),
            read_only: true,
            name: "tmp".into(),
            path: "/private/tmp".into(),
            checkout_id: None,
        });
        s.set_file_roots_for_test(list);
        cx.notify();
    });
    // Writable Files/Git pickers stay on "api" and never include the read_only grant.
    assert_eq!(shown_root(&shell, sid, vcx).as_deref(), Some("api"));
    slot_state.read_with(vcx, |s, _| {
        let crate::state::FileRoots::Ready(list) = s.file_roots() else {
            panic!("expected ready workspace roots");
        };
        assert!(list.iter().all(|root| !root.read_only));
        assert_eq!(list.len(), 3);
    });
    // Opening a file inside /tmp (symlink alias of /private/tmp) opens it
    // read-only in Files without switching the writable root picker off "api".
    open_link(&shell, sid, "/tmp/notes.rs:12", vcx);
    assert_eq!(shown_root(&shell, sid, vcx).as_deref(), Some("api"));
    shell.read_with(vcx, |shell, cx| {
        let slot = &shell.tiles.slots[&sid];
        assert!(slot.dock.open);
        let DockSurface::Files(id) = slot.dock.active else {
            panic!("expected Files tab active");
        };
        let panel = &slot.files[&id];
        assert_eq!(panel.read(cx).tab_title().as_ref(), "notes.rs");
    });
}

#[gpui::test]
fn git_names_its_project_whenever_the_chat_has_several_roots(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, sid) = workspace_board(cx);
    let slot_state = shell.read_with(vcx, |shell, _| shell.tiles.slots[&sid].state.clone());
    let root = |space: Option<&str>, git: bool| cypher_proto::ChatFileRoot {
        space_id: space.map(str::to_owned),
        grant_id: None,
        read_only: false,
        name: space.unwrap_or("BOB").into(),
        path: format!("/src/{}", space.unwrap_or("bob")),
        checkout_id: git.then(|| format!("co-{}", space.unwrap_or("bob"))),
    };
    let names = |choice: Option<(Vec<cypher_proto::ChatFileRoot>, cypher_proto::ChatFileRoot)>| {
        choice.map(|(choices, shown)| {
            let names: Vec<String> = choices.into_iter().map(|root| root.name).collect();
            (names, shown.name)
        })
    };
    // Two checkouts: a menu of both.
    let two = slot_state.read_with(vcx, |s, _| names(s.git_root_choice()));
    assert_eq!(two, Some((vec!["api".into(), "web".into()], "api".into())));
    // One checkout among several roots, with Files on the other project:
    // Git still names the checkout it shows (a label, one choice).
    slot_state.update(vcx, |s, _| {
        s.set_file_roots_for_test(vec![
            root(None, false),
            root(Some("api"), true),
            root(Some("web"), false),
        ]);
        s.chat_roots_pick_for_test(Some("web"));
        assert_eq!(s.files_root().map(|r| r.name.as_str()), Some("web"));
    });
    let one = slot_state.read_with(vcx, |s, _| names(s.git_root_choice()));
    assert_eq!(one, Some((vec!["api".into()], "api".into())));
    // The workspace's folder alone: nothing to name.
    slot_state.update(vcx, |s, _| {
        s.set_file_roots_for_test(vec![root(None, false)])
    });
    assert_eq!(slot_state.read_with(vcx, |s, _| s.git_root_choice()), None);
}

// ---- Workspace switches keep each one's dock ----

fn a_turn(head: &str) -> std::sync::Arc<cypher_proto::TurnChanges> {
    std::sync::Arc::new(cypher_proto::TurnChanges {
        cwd: "/data/bots/x".into(),
        base: "t0".into(),
        head: head.into(),
        files: Vec::new(),
        file_count: 1,
        additions: 1,
        deletions: 0,
    })
}

fn dock_of(
    shell: &Entity<Shell>,
    sid: SlotId,
    cx: &mut gpui::VisualTestContext,
) -> (bool, Vec<dock::DockSurface>, dock::DockSurface) {
    shell.read_with(cx, |shell, _| {
        let slot = &shell.tiles.slots[&sid];
        (slot.dock.open, slot.dock.surfaces.clone(), slot.dock.active)
    })
}

#[gpui::test]
fn switching_workspaces_keeps_each_ones_dock(cx: &mut gpui::TestAppContext) {
    use crate::prefs::WindowMode;
    let ui = tempfile::tempdir().unwrap().keep();
    let (shell, vcx) = windowed_board(ui, &["bob", "ann"], cx);
    let bob = shell.read_with(vcx, |shell, _| shell.board.slot.unwrap());
    shell.update(vcx, |shell, cx| {
        shell.toggle_dock(bob, cx);
        shell.open_turn_diff(bob, a_turn("t1"), None, cx);
    });
    let left = dock_of(&shell, bob, vcx);
    assert!(left.0 && left.1.len() == 1);

    // Shift+↓ to the next workspace: bob's slot stays, hidden.
    shell.update(vcx, |shell, cx| shell.step_workspace(true, cx));
    vcx.run_until_parked();
    let ann = shell.read_with(vcx, |shell, _| shell.board.slot.unwrap());
    assert_ne!(ann, bob);
    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("ann-chat"));
    shell.read_with(vcx, |shell, _| {
        assert!(shell.tiles.slots.contains_key(&bob));
        assert!(shell.board.kept.holds(bob));
        // Only the shown one takes keys, follow and seen-marking.
        assert_eq!(shell.focused_slot(), Some(ann));
        assert_eq!(shell.shown_chats(), vec!["ann-chat".to_string()]);
        assert!(!shell.tiles.slots[&ann].dock.open);
    });
    assert_eq!(
        shell
            .read_with(vcx, |shell, cx| shell.state.read(cx).selected_chat.clone())
            .as_deref(),
        Some("ann-chat"),
        "main follows the one in front"
    );
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Shift+↑ back: the same slot, its dock as left.
    shell.update(vcx, |shell, cx| shell.step_workspace(false, cx));
    vcx.run_until_parked();
    assert_eq!(shell.read_with(vcx, |shell, _| shell.board.slot), Some(bob));
    assert_eq!(dock_of(&shell, bob, vcx), left);
    // The switcher (a picker row) does the same.
    shell.update(vcx, |shell, cx| shell.open_bot("ann", cx));
    shell.update(vcx, |shell, cx| shell.open_bot("bob", cx));
    assert_eq!(shell.read_with(vcx, |shell, _| shell.board.slot), Some(bob));
    assert_eq!(dock_of(&shell, bob, vcx), left);
    // The Sessions view and back.
    shell.update(vcx, |shell, cx| {
        shell.set_window_mode(WindowMode::Projects, cx);
        shell.set_window_mode(WindowMode::Botboard, cx);
    });
    assert_eq!(shell.read_with(vcx, |shell, _| shell.board.slot), Some(bob));
    assert_eq!(dock_of(&shell, bob, vcx), left);
    // Coming back with the dock open, the detail panel stays shut.
    shell.update(vcx, |shell, cx| shell.open_bot("ann", cx));
    shell.update(vcx, |shell, cx| shell.open_panel(PanelItem::Activity, cx));
    shell.update(vcx, |shell, cx| shell.open_bot("bob", cx));
    assert_eq!(board_side(&shell, bob, vcx), (true, false));
    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.board.side),
        bots::BoardSide::Dock
    );

    // A kept workspace deleted while hidden lets its slot go.
    shell.read_with(vcx, |shell, _| assert!(shell.board.kept.holds(ann)));
    shell.update(vcx, |shell, cx| {
        shell.state.update(cx, |s, cx| {
            s.apply_bots(vec![test_bot("bob")]);
            s.apply_chats(vec![
                test_chat("a", false),
                cypher_proto::Chat {
                    cwd: Some("/data/bots/bob".into()),
                    ..test_bot_chat("bob")
                },
            ]);
            cx.notify();
        });
    });
    vcx.run_until_parked();
    shell.read_with(vcx, |shell, _| {
        assert!(!shell.tiles.slots.contains_key(&ann));
        assert!(!shell.board.kept.holds(ann));
        assert_eq!(shell.board.slot, Some(bob));
    });
}

#[gpui::test]
fn the_oldest_kept_workspace_goes_and_comes_back_from_prefs(cx: &mut gpui::TestAppContext) {
    let names: Vec<String> = (0..=bots::KEPT_BOARD_SLOTS + 1)
        .map(|ix| format!("w{ix}"))
        .collect();
    let ids: Vec<&str> = names.iter().map(String::as_str).collect();
    let ui = tempfile::tempdir().unwrap().keep();
    let (shell, vcx) = windowed_board(ui.clone(), &ids, cx);
    let first = shell.read_with(vcx, |shell, _| shell.board.slot.unwrap());
    shell.update(vcx, |shell, cx| {
        shell.toggle_dock(first, cx);
        shell.open_turn_diff(first, a_turn("t1"), None, cx);
        shell.open_turn_diff(first, a_turn("t2"), None, cx);
    });
    // Visit every other workspace: one more than the kept ones fit.
    for id in &ids[1..] {
        shell.update(vcx, |shell, cx| shell.open_bot(id, cx));
    }
    shell.read_with(vcx, |shell, _| {
        assert!(!shell.tiles.slots.contains_key(&first), "the oldest went");
        let held = shell
            .tiles
            .slots
            .keys()
            .filter(|sid| shell.board.holds(**sid))
            .count();
        assert_eq!(held, bots::KEPT_BOARD_SLOTS + 1);
    });
    // Its docks were saved as it left; a new slot brings them back.
    shell.update(vcx, |shell, cx| shell.open_bot(ids[0], cx));
    let again = shell.read_with(vcx, |shell, _| shell.board.slot.unwrap());
    assert_ne!(again, first);
    let (open, surfaces, active) = dock_of(&shell, again, vcx);
    assert!(open);
    assert_eq!(surfaces.len(), 2);
    assert_eq!(active, surfaces[1], "the tab in front stays in front");
    shell.read_with(vcx, |shell, cx| {
        let docks = shell.slot_docks(&shell.tiles.slots[&again], cx);
        let heads: Vec<String> = docks
            .surfaces
            .iter()
            .map(|saved| match saved {
                crate::prefs::SavedSurface::Turn { turn } => turn.head.clone(),
                other => panic!("not a turn: {other:?}"),
            })
            .collect();
        assert_eq!(heads, vec!["t1".to_string(), "t2".into()]);
    });
    // …and it is written to disk.
    vcx.executor()
        .advance_clock(Duration::from_millis(SAVE_DEBOUNCE_MS + 50));
    vcx.run_until_parked();
    let written = UiSettings::load(&ui);
    let saved = &written.session_docks["w0-chat"];
    assert!(saved.right_open);
    assert_eq!(saved.surfaces.len(), 2);
    assert_eq!(saved.active_surface, Some(1));
}

/// A restart: a session's saved Files and Git tabs come back on their
/// views; the workspace chat's root pick too, and a Files tab saved on a
/// root no longer shown drops its file quietly.
#[gpui::test]
fn saved_dock_tabs_come_back_after_a_restart(cx: &mut gpui::TestAppContext) {
    use crate::prefs::{SavedGitScope, SavedRoot, SavedSurface, SessionDock};
    let ui = tempfile::tempdir().unwrap().keep();
    let files = |root: Option<&str>, file: &str, line| SavedSurface::Files {
        root: root.map(str::to_owned),
        file: Some(file.into()),
        line,
    };
    UiSettings {
        session_docks: std::collections::HashMap::from([(
            "bob-chat".to_string(),
            SessionDock {
                right_open: true,
                surfaces: vec![
                    SavedSurface::Git {
                        scope: SavedGitScope::Branch,
                        base_ref: Some("main".into()),
                    },
                    files(Some("web"), "app/page.tsx", Some(12)),
                    files(Some("gone"), "x.rs", None),
                    SavedSurface::Git {
                        scope: SavedGitScope::History,
                        base_ref: None,
                    },
                ],
                active_surface: Some(1),
                root_pick: Some(SavedRoot {
                    space_id: Some("web".into()),
                }),
                used_at: 1,
                ..Default::default()
            },
        )]),
        ..Default::default()
    }
    .save(&ui)
    .unwrap();
    let (shell, vcx, sid) = workspace_board_in(ui, cx);
    let (open, surfaces, active) = dock_of(&shell, sid, vcx);
    assert!(open);
    assert_eq!(surfaces.len(), 4);
    assert_eq!(active, surfaces[1]);
    assert_eq!(shown_root(&shell, sid, vcx).as_deref(), Some("web"));
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    shell.read_with(vcx, |shell, cx| {
        let docks = shell.slot_docks(&shell.tiles.slots[&sid], cx);
        assert_eq!(
            docks.surfaces,
            vec![
                SavedSurface::Git {
                    scope: SavedGitScope::Branch,
                    base_ref: Some("main".into()),
                },
                // Back on its file (its line waits for the text).
                files(Some("web"), "app/page.tsx", Some(12)),
                // Saved on a root not shown now: the tree alone.
                SavedSurface::Files {
                    root: Some("web".into()),
                    file: None,
                    line: None,
                },
                SavedSurface::Git {
                    scope: SavedGitScope::History,
                    base_ref: None,
                },
            ]
        );
        assert_eq!(docks.active_surface, Some(1));
        assert_eq!(
            docks.root_pick,
            Some(SavedRoot {
                space_id: Some("web".into())
            })
        );
        // Restored Files tabs got their composer hookup with the frame.
        let slot = &shell.tiles.slots[&sid];
        assert_eq!(slot.files_subs.len(), slot.files.len());
    });
}

// ---- A workspace chat in topics (docs/design/workspace-segments.md §8) ----

fn topic_row(id: &str, seq: u32, state: &str) -> cypher_proto::BotSegment {
    serde_json::from_value(serde_json::json!({
        "id": id, "botId": "bob", "chatId": id.split(':').next().unwrap(), "seq": seq,
        "state": state, "reason": "idle", "openedAt": 1_764_230_400_000_i64 + i64::from(seq),
    }))
    .unwrap()
}

/// A chat row of workspace bob: its current topic (`main`) or a closed one.
fn topic_chat(id: &str, closed: bool) -> cypher_proto::Chat {
    let mut marker = cypher_proto::BotChat::owner("bob");
    if closed {
        marker.thread = cypher_proto::BotThread::Segment;
    }
    cypher_proto::Chat {
        cwd: Some("/data/bots/bob".into()),
        bot: Some(marker),
        ..test_chat(id, false)
    }
}

fn entry(id: &str, role: cypher_doc::MessageRole, text: &str) -> cypher_doc::SessionMessageEntry {
    cypher_doc::SessionMessageEntry {
        id: id.into(),
        role,
        parts: vec![cypher_doc::MessagePart::Text {
            id: format!("{id}-t"),
            text: text.into(),
            agent_text: None,
        }],
        ..crate::test_fixtures::entry()
    }
}

/// Bob's chat moves on to topic 2 (closed topic 1 in the index).
fn roll_bob_over(state: &Entity<AppState>, cx: &mut gpui::VisualTestContext) {
    state.update(cx, |s, cx| {
        let mut bot = test_bot("bob");
        bot.chat_id = "bob-chat-2".into();
        s.apply_bots(vec![bot]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("bob-chat", true),
            topic_chat("bob-chat-2", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                topic_row("bob-chat", 1, "closed"),
                topic_row("bob-chat-2", 2, "open"),
            ],
            ..Default::default()
        });
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn row_ids(
    transcript: &Entity<crate::transcript::Transcript>,
    cx: &mut gpui::VisualTestContext,
) -> Vec<String> {
    transcript.read_with(cx, |t, _| {
        t.rows().iter().map(|r| r.id.to_string()).collect()
    })
}

/// A rollover while the owner is typing: the board follows `Bot.chatId`,
/// the draft moves into the new topic's composer, and the old topic is the
/// newest folded card above the new one, after its divider.
#[gpui::test]
fn the_board_follows_a_rollover_with_the_draft(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, sid) = workspace_board(cx);
    let composer = shell.read_with(vcx, |shell, _| shell.tiles.slots[&sid].composer.clone());
    composer.update(vcx, |composer, cx| {
        composer.seed_draft("bob-chat", "half a thought".into(), cx)
    });
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    roll_bob_over(&state, vcx);
    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("bob-chat-2"));
    let (composer, transcript) = shell.read_with(vcx, |shell, _| {
        let slot = &shell.tiles.slots[&shell.board.slot.unwrap()];
        (slot.composer.clone(), slot.transcript.clone())
    });
    assert_eq!(
        composer.read_with(vcx, |c, cx| c.current_draft(cx)),
        "half a thought"
    );
    let ids = row_ids(&transcript, vcx);
    assert_eq!(
        ids.get(..1),
        Some(&["topic-divider:bob-chat-2".to_string()][..]),
        "{ids:?}"
    );
    assert!(
        ids.iter().all(|id| !id.starts_with("topic-card:")),
        "live transcript never prepends historical topic cards: {ids:?}"
    );
    // The current topic's opening post draws nothing of its own.
    let slot_state = shell.read_with(vcx, |shell, _| {
        shell.tiles.slots[&shell.board.slot.unwrap()].state.clone()
    });
    slot_state.update(vcx, |s, cx| {
        let post = cypher_doc::SessionMessageEntry {
            id: "topic-bob-chat-2".into(),
            role: cypher_doc::MessageRole::Assistant,
            parts: vec![cypher_doc::MessagePart::Post {
                id: "p".into(),
                text: "New topic. The earlier conversation is in this workspace's history.".into(),
                from: cypher_proto::BotPost::Topic {
                    segment_id: "bob-chat-2".into(),
                    prev_segment_id: Some("bob-chat".into()),
                    reason: cypher_proto::SegmentReason::Idle,
                },
            }],
            ..crate::test_fixtures::entry()
        };
        s.apply_transcript(vec![
            post,
            entry("m-1", cypher_doc::MessageRole::User, "hello again"),
        ]);
        cx.notify();
    });
    vcx.run_until_parked();
    let ids = row_ids(&transcript, vcx);
    assert!(
        ids.iter().all(|id| !id.starts_with("topic-bob-chat-2")),
        "the post's text is not drawn: {ids:?}"
    );
    assert_eq!(ids.len(), 2, "{ids:?}");
}

/// An empty new topic renders the minimal New Topic canvas with per-chat
/// digest disclosure and History action, and exits cleanly once the first
/// message arrives.
#[gpui::test]
fn empty_new_topic_canvas_toggles_digest_opens_history_and_exits_on_message(
    cx: &mut gpui::TestAppContext,
) {
    use bots::PanelItem;
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    roll_bob_over(&state, vcx);
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(
        vcx.debug_bounds("new-topic-canvas").is_some(),
        "empty new topic shows the minimal New Topic canvas"
    );
    let digest_bounds = vcx
        .debug_bounds("new-topic-digest-toggle")
        .expect("What I was handed pill");
    assert!(
        vcx.debug_bounds("new-topic-history").is_some(),
        "History pill renders on empty new topic canvas"
    );

    // Clicking "What I was handed" fetches GetTopicDigest for this chat only.
    shell.update(vcx, |shell, _| {
        shell.board.call_replies.push_back(Ok(
            serde_json::json!({ "text": "Carried summary for bob-chat-2." }),
        ));
    });
    vcx.simulate_click(digest_bounds.center(), gpui::Modifiers::none());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("new-topic-digest-body").is_some(),
        "digest body expands inline below the pills"
    );
    let calls = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    assert!(
        calls
            .iter()
            .any(|(m, p)| m == methods::GET_TOPIC_DIGEST && p["chatId"] == "bob-chat-2"),
        "expected GetTopicDigest for bob-chat-2, got {calls:?}"
    );
    // Digest open state is keyed strictly by chat_id (isolated across chats).
    assert!(shell.read_with(vcx, |shell, _| {
        shell.board.new_topic_digest_open.contains("bob-chat-2")
            && !shell.board.new_topic_digest_open.contains("bob-chat-3")
    }));

    // Clicking "History" opens the History panel (re-query bounds since
    // expanding the digest body shifted the centered column).
    let history_bounds = vcx.debug_bounds("new-topic-history").expect("History pill");
    vcx.simulate_click(history_bounds.center(), gpui::Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.board.panel.clone()),
        Some(PanelItem::History)
    );

    // Once the first message arrives, the empty canvas exits immediately.
    let slot_state = shell.read_with(vcx, |shell, _| {
        shell.tiles.slots[&shell.board.slot.unwrap()].state.clone()
    });
    slot_state.update(vcx, |s, cx| {
        s.apply_transcript(vec![entry(
            "m-first",
            cypher_doc::MessageRole::User,
            "first message",
        )]);
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("new-topic-canvas").is_none(),
        "empty canvas exits as soon as a real message exists"
    );
}

/// A card's Open shows the earlier topic in the panel, read-only and
/// loaded only then; a legacy range shows only its own entries; the panel
/// moving on lets it go.
#[gpui::test]
fn an_earlier_topic_opens_read_only_in_the_panel(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    roll_bob_over(&state, vcx);
    // Nothing of the earlier topic is loaded before it is opened.
    assert!(
        shell
            .read_with(vcx, |shell, _| shell.topic_peek_for_test("bob-chat"))
            .is_none()
    );
    // The card's Open (its click is the transcript's event).
    let transcript = shell.read_with(vcx, |shell, _| {
        shell.tiles.slots[&shell.board.slot.unwrap()]
            .transcript
            .clone()
    });
    transcript.update(vcx, |_, cx| {
        cx.emit(crate::transcript::TranscriptEvent::OpenTopic {
            segment_id: "bob-chat".into(),
        })
    });
    vcx.run_until_parked();
    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.board.panel.clone()),
        Some(PanelItem::Topic("bob-chat".into()))
    );
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let (peek, view) = shell
        .read_with(vcx, |shell, _| shell.topic_peek_for_test("bob-chat"))
        .expect("loaded on open");
    assert_eq!(
        peek.read_with(vcx, |s, _| s.selected_chat.clone())
            .as_deref(),
        Some("bob-chat")
    );
    peek.update(vcx, |s, cx| {
        s.apply_transcript(vec![
            entry("m-1", cypher_doc::MessageRole::User, "first"),
            entry("m-2", cypher_doc::MessageRole::Assistant, "second"),
        ]);
        cx.notify();
    });
    vcx.run_until_parked();
    assert!(!row_ids(&view, vcx).is_empty());

    // A legacy range of an old chat: only its entries.
    state.update(vcx, |s, cx| {
        let mut chats = s.chats.clone();
        chats.push(topic_chat("x0", true));
        s.apply_chats(chats);
        let mut records = s.bot_records.clone();
        let mut range = topic_row("x0:2", 0, "closed");
        range.range = Some(cypher_proto::SegmentRange {
            from: "m-2".into(),
            to: "m-3".into(),
        });
        records.segments.insert(0, range);
        s.apply_bot_records(records);
        cx.notify();
    });
    shell.update(vcx, |shell, cx| {
        shell.show_panel(PanelItem::Topic("x0:2".into()), cx)
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        shell
            .read_with(vcx, |shell, _| shell.topic_peek_for_test("bob-chat"))
            .is_none(),
        "the topic panel let the other topic go"
    );
    let (peek, view) = shell
        .read_with(vcx, |shell, _| shell.topic_peek_for_test("x0"))
        .expect("the old chat");
    peek.update(vcx, |s, cx| {
        s.apply_transcript(
            (1..=4)
                .map(|i| entry(&format!("m-{i}"), cypher_doc::MessageRole::User, "x"))
                .collect(),
        );
        cx.notify();
    });
    vcx.run_until_parked();
    let entries: std::collections::BTreeSet<String> = view.read_with(vcx, |t, _| {
        t.rows().iter().map(|r| r.entry_id.to_string()).collect()
    });
    assert_eq!(
        entries.into_iter().collect::<Vec<_>>(),
        ["m-2".to_string(), "m-3".to_string()]
    );
}

/// A history hit in an earlier topic opens it and lands on the entry with
/// the words highlighted; one in the current topic scrolls the chat.
#[gpui::test]
fn a_history_hit_opens_its_topic_at_the_entry(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    roll_bob_over(&state, vcx);
    shell.update(vcx, |shell, cx| shell.open_history(cx));
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.board.panel.clone()),
        Some(PanelItem::History)
    );
    // The host's search answered (the RPC itself is the engine's): a hit
    // in topic 1 opens it and lands there once its doc arrives.
    let segments = state.read_with(vcx, |s, _| s.bot_records.segments.clone());
    let hit: bots::history::TopicHit = serde_json::from_value(serde_json::json!({
        "segmentId": "bob-chat", "chatId": "bob-chat", "seq": 1, "entryId": "m-7",
        "at": 1, "role": "user", "excerpt": "merge when green", "matches": [[0, 5]], "score": -1.0,
    }))
    .unwrap();
    let target = bots::history::jump_target(&hit, &segments, "bob-chat-2");
    assert!(!target.current);
    shell.update(vcx, |shell, cx| {
        shell.jump_to_entry(target, Some("merge".into()), cx)
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.board.panel.clone()),
        Some(PanelItem::Topic("bob-chat".into()))
    );
    let (peek, view) = shell
        .read_with(vcx, |shell, _| shell.topic_peek_for_test("bob-chat"))
        .unwrap();
    peek.update(vcx, |s, cx| {
        s.apply_transcript(
            (1..=9)
                .map(|i| {
                    let text = if i == 7 { "merge when green" } else { "filler" };
                    entry(&format!("m-{i}"), cypher_doc::MessageRole::User, text)
                })
                .collect(),
        );
        cx.notify();
    });
    vcx.run_until_parked();
    view.read_with(vcx, |t, _| {
        assert!(!t.is_pinned(), "landed on the hit, not the bottom");
        assert!(t.find_open());
        assert_eq!(t.find_status().1, 1, "the words are highlighted");
    });
}

/// Legacy `botDecisions` rows in `AppState.bot_records.decisions` are decoded
/// harmlessly for compatibility, but expose zero Decisions UI entries anywhere
/// on the Workspace board, toolbar, global sheet, or empty New Topic canvas.
#[gpui::test]
fn legacy_decisions_never_surface_in_workspace_ui(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    let decision = |id: &str, at: i64, extra: serde_json::Value| -> cypher_proto::BotDecision {
        let mut fields = serde_json::json!({
            "id": id, "botId": "bob", "at": at, "recordedAt": at, "text": format!("decision {id}"),
            "words": "words", "segmentId": "bob-chat", "chatId": "bob-chat", "entryId": "m-1",
        });
        for (k, v) in extra.as_object().unwrap() {
            fields[k] = v.clone();
        }
        serde_json::from_value(fields).unwrap()
    };
    state.update(vcx, |s, cx| {
        s.apply_bot_records(cypher_proto::BotRecords {
            decisions: vec![
                decision("d1", 10, serde_json::json!({})),
                decision("d0", 5, serde_json::json!({"supersededBy": "d1"})),
                decision(
                    "d2",
                    12,
                    serde_json::json!({"undo": {"undone": true, "at": 20}}),
                ),
            ],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bot-base-decisions").is_none());
    assert!(vcx.debug_bounds("bot-header-decisions").is_none());
    assert!(vcx.debug_bounds("bot-toolbar-menu-decisions").is_none());
    assert!(vcx.debug_bounds("decision-edit-d1").is_none());
    assert!(vcx.debug_bounds("decisions-undone").is_none());

    shell.update(vcx, |shell, cx| {
        shell.open_panel(PanelItem::History, cx);
        shell.settle_panel_for_test();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-sheet-tab-decisions").is_none());
}

#[gpui::test]
fn shortcuts_only_send_after_confirmation(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    state.update(vcx, |state, cx| {
        state.bot_records.shortcuts = [
            ("plain", "Status?"),
            ("input", "Fix {input}"),
            ("required", "{input}"),
        ]
        .into_iter()
        .map(|(id, request)| cypher_proto::BotShortcut {
            id: id.into(),
            bot_id: "bob".into(),
            label: id.into(),
            request: request.into(),
            icon: None,
            order: 0,
            created_at: 1,
            updated_at: 1,
        })
        .collect();
        cx.notify();
    });
    let refresh = |vcx: &mut gpui::VisualTestContext| {
        vcx.run_until_parked();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    };
    let click = |name: &'static str, vcx: &mut gpui::VisualTestContext| {
        let bounds = vcx
            .debug_bounds(name)
            .unwrap_or_else(|| panic!("missing {name}"));
        vcx.simulate_click(bounds.center(), Default::default());
        refresh(vcx);
    };
    let sends = |vcx: &mut gpui::VisualTestContext| {
        shell
            .update(vcx, |shell, _| shell.board_calls_for_test())
            .into_iter()
            .filter_map(|(method, value)| (method == "send").then_some(value))
            .collect::<Vec<_>>()
    };
    refresh(vcx);
    click("bot-shortcut-plain", vcx);
    assert!(sends(vcx).is_empty());
    click("board-confirm-cancel", vcx);
    assert!(vcx.debug_bounds("board-confirm-dialog").is_none());
    assert!(sends(vcx).is_empty());

    click("bot-shortcut-plain", vcx);
    click("board-confirm-ok", vcx);
    assert_eq!(sends(vcx), [serde_json::json!("Status?")]);
    click("bot-shortcut-input", vcx);
    assert!(sends(vcx).is_empty());
    vcx.simulate_keystrokes("4 2");
    refresh(vcx);
    click("board-confirm-ok", vcx);
    assert_eq!(sends(vcx), [serde_json::json!("Fix 42")]);

    click("bot-shortcut-required", vcx);
    click("board-confirm-ok", vcx);
    vcx.simulate_keystrokes("enter");
    refresh(vcx);
    assert!(vcx.debug_bounds("board-confirm-dialog").is_some());
    assert!(sends(vcx).is_empty());
    vcx.simulate_keystrokes("escape");
    refresh(vcx);
    assert!(vcx.debug_bounds("board-confirm-dialog").is_none());
    assert!(sends(vcx).is_empty());
}

/// New topic asks for confirmation, then sends `/topic` from the workspace chat's composer.
#[gpui::test]
fn new_topic_sends_the_topic_command(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, _) = workspace_board(cx);
    shell.update(vcx, |shell, _| {
        shell.board_calls_for_test();
    });
    let button = vcx
        .debug_bounds("bot-header-new-topic")
        .expect("the header's New topic");
    vcx.simulate_click(button.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("board-confirm-dialog").is_some(),
        "clicking header New topic should ask for confirmation first"
    );
    let calls_before = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    assert!(
        calls_before.is_empty(),
        "must not send before confirm: {calls_before:?}"
    );

    // Cancelling dismisses the modal without sending `/topic`.
    let cancel = vcx
        .debug_bounds("board-confirm-cancel")
        .expect("Cancel button in confirm dialog");
    vcx.simulate_click(cancel.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("board-confirm-dialog").is_none());
    let calls_cancelled = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    assert!(
        calls_cancelled.is_empty(),
        "cancelling must not send `/topic`: {calls_cancelled:?}"
    );

    // Confirming sends `/topic`.
    vcx.simulate_click(button.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let ok = vcx
        .debug_bounds("board-confirm-ok")
        .expect("Confirm button in confirm dialog");
    vcx.simulate_click(ok.center(), Default::default());
    vcx.run_until_parked();
    let calls = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    assert!(
        calls.contains(&("send".to_string(), serde_json::json!("/topic"))),
        "{calls:?}"
    );
}

/// The Workspace toolbar lives in the sidebar header beside New workspace (`+`),
/// folds into `…` when narrow and unfolds as the sidebar widens, and the Topic
/// card header's New topic button stays vertically aligned with the floating
/// rail's Side panel button.
#[gpui::test]
fn sidebar_workspace_toolbar_folds_by_width_and_aligns_new_topic_with_rail(
    cx: &mut gpui::TestAppContext,
) {
    let (shell, vcx, sid) = workspace_board(cx);
    // 1. Vertical alignment: New topic in the Topic card header matches the
    //    floating rail's Side panel button centerline (0.0px offset).
    let new_topic = vcx
        .debug_bounds("bot-header-new-topic")
        .expect("the primary topic header's New topic button");
    let rail_dock_id: &'static str = Box::leak(format!("rail-dock-{sid}").into_boxed_str());
    let rail_dock = vcx
        .debug_bounds(rail_dock_id)
        .expect("the primary topic rail's Side panel button");
    let delta_y = (f32::from(new_topic.center().y) - f32::from(rail_dock.center().y)).abs();
    assert!(
        delta_y <= 0.5,
        "new topic ({:?}) and rail side panel ({:?}) centerlines should align (delta={delta_y})",
        new_topic.center().y,
        rail_dock.center().y,
    );

    // 2. At default sidebar width (256px), all 5 toolbar actions fold into `…`,
    //    and redundant bottom sidebar History / Decisions / Memory rows and the
    //    retired Decisions entry are gone.
    assert!(vcx.debug_bounds("bot-base-history").is_none());
    assert!(vcx.debug_bounds("bot-base-decisions").is_none());
    assert!(vcx.debug_bounds("bot-base-memory").is_none());
    let more = vcx
        .debug_bounds("bot-toolbar-more")
        .expect("overflow menu trigger at default sidebar width");
    assert!(vcx.debug_bounds("bot-header-history").is_none());
    assert!(vcx.debug_bounds("bot-header-decisions").is_none());
    vcx.simulate_click(more.center(), Default::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-toolbar-menu").is_some());
    assert!(vcx.debug_bounds("bot-toolbar-menu-decisions").is_none());
    let history_item = vcx
        .debug_bounds("bot-toolbar-menu-history")
        .expect("History item inside overflow menu");
    assert!(vcx.debug_bounds("bot-toolbar-menu-settings").is_some());
    vcx.simulate_click(history_item.center(), Default::default());
    vcx.run_until_parked();
    assert!(
        shell.read_with(vcx, |shell, _| matches!(
            shell.board.panel,
            Some(super::bots::PanelItem::History)
        )),
        "clicking History in the overflow menu should open the History sheet"
    );
    // Global sheet tab bar omits retired Decisions tab.
    assert!(vcx.debug_bounds("bot-sheet-tab-history").is_some());
    assert!(vcx.debug_bounds("bot-sheet-tab-decisions").is_none());
    assert!(vcx.debug_bounds("bot-sheet-tab-memory").is_some());

    // 3. Intermediate width (330px): first two (History, Memory) unfold inline
    //    without squeezing the workspace tag, while the remaining three stay in `…`.
    shell.update(vcx, |shell, cx| {
        shell.close_panel(cx);
        shell.settings.sidebar_width = 330.0;
        shell.motion.sidebar_tween = None;
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-header-history").is_some());
    assert!(vcx.debug_bounds("bot-header-memory").is_some());
    assert!(vcx.debug_bounds("bot-header-decisions").is_none());
    assert!(vcx.debug_bounds("bot-header-settings").is_none());
    assert!(vcx.debug_bounds("bot-toolbar-more").is_some());

    // 4. Max sidebar width (400px): all 5 remaining toolbar actions fit inline
    //    cleanly with no overflow button needed.
    shell.update(vcx, |shell, cx| {
        shell.settings.sidebar_width = crate::prefs::SIDEBAR_MAX;
        shell.motion.sidebar_tween = None;
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    for id in [
        "bot-header-history",
        "bot-header-memory",
        "bot-header-activity",
        "bot-header-pause",
        "bot-header-settings",
    ] {
        assert!(
            vcx.debug_bounds(id).is_some(),
            "expected {id} at SIDEBAR_MAX"
        );
    }
    assert!(vcx.debug_bounds("bot-header-decisions").is_none());
    assert!(vcx.debug_bounds("bot-toolbar-more").is_none());
}

/// A workspace routine's question answered in its Needs you card, whatever
/// it takes (docs/design/commands.md §13): one pick, the comment after it, a
/// typed answer, several picks, a batch stepped through page by page; a
/// question answered elsewhere and one the host stopped waiting on.
/// A plan's session whose goal is blocked waits on the owner like a
/// question (docs/design/commands.md §14.5): Needs you lists it with the
/// blocker, and its card settles it with the goal strip's actions —
/// Resume, an answer that resumes, Edit (saved in place) and Clear — each a
/// `SetChatGoal` to the session's host. A goal the host resumed leaves.
#[gpui::test]
fn a_blocked_goal_is_settled_in_its_needs_you_card(cx: &mut gpui::TestAppContext) {
    use cypher_proto::{SessionStatus, StepState, WorkState};
    let ui = tempfile::tempdir().unwrap().keep();
    cx.update(|cx| {
        gpui_tokio::init(cx);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        crate::terminal::panel::init(cx);
        cx.set_reduce_motion(true);
    });
    UiSettings {
        window_mode: crate::prefs::WindowMode::Botboard,
        botboard_bot: Some("bob".into()),
        ..Default::default()
    }
    .save(&ui)
    .unwrap();
    let state = cx.new(|_| AppState::new());
    let boot = EngineBootConfig {
        data_dir: ui.clone(),
        ipc_socket: cypher_env::ipc_socket(&ui).unwrap(),
        edge_url: "http://127.0.0.1:1".into(),
        edge_token: None,
        org_id: None,
        workos_client_id: None,
        default_harness: cypher_proto::HarnessId::Mock,
    };
    let (shell, vcx) = cx.add_window_view({
        let state = state.clone();
        move |_, cx| Shell::new(state, boot, ui, cx)
    });

    // A plan's worker session, its goal blocked.
    let mut worker = test_chat("s1", false);
    worker.title = Some("Wire the importer".into());
    let mut work = crate::test_fixtures::bot_work("w1", "bob");
    work.state = WorkState::Running;
    work.steps[0].state = StepState::Running;
    work.steps[0].sessions = vec!["s1".into()];
    let goal = |id: &str, objective: &str| cypher_proto::ChatGoal {
        id: id.into(),
        objective: objective.into(),
        status: cypher_proto::goal_status::BLOCKED.into(),
        started_at: 1,
        updated_at: 2,
        iteration: 3,
        automatic_responses: 3,
        tool_free_repeats: 0,
        last_tool_free_fingerprint: None,
        safety_pause: None,
        token_budget: None,
        tokens_used: 0,
        time_budget_secs: None,
        active_secs: 0,
        active_since: None,
        waiting: None,
        stopped_reason: Some("Needs an API key".into()),
        summary: None,
        pending: None,
        set_by: Default::default(),
    };
    let row = |goal: Option<cypher_proto::ChatGoal>| cypher_proto::Session {
        chat_id: "s1".into(),
        device_id: "dev".into(),
        status: SessionStatus::Idle,
        updated_at: Utc::now(),
        asking: goal.as_ref().and_then(cypher_proto::SessionAsk::for_goal),
        ..crate::test_fixtures::session()
    };
    state.update(vcx, |s, cx| {
        s.connection = ConnectionStatus::Ready;
        s.workspace_scope = Some(WorkspaceScope::Local);
        s.auth = Some(AuthState::SignedOut);
        s.local_device_id = Some("dev".into());
        s.apply_bots(vec![test_bot("bob")]);
        s.apply_chats(vec![test_chat("a", false), test_bot_chat("bob"), worker]);
        s.apply_sessions(vec![row(Some(goal("g1", "Import the CSVs")))]);
        s.apply_bot_records(cypher_proto::BotRecords {
            work: vec![work],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    let draw = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    };
    shell.update(vcx, |shell, cx| {
        shell.pages.setup_dismissed = true;
        shell.open_bot("bob", cx);
        shell.open_panel(PanelItem::NeedsYou, cx);
    });
    draw(vcx);
    let click = |vcx: &mut gpui::VisualTestContext, id: &'static str| {
        draw(vcx);
        let bounds = vcx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("{id} is on the card"));
        vcx.simulate_click(bounds.center(), gpui::Modifiers::none());
        draw(vcx);
    };
    let shown = |vcx: &mut gpui::VisualTestContext, id: &'static str| {
        draw(vcx);
        vcx.debug_bounds(id).is_some()
    };
    let sent = |vcx: &mut gpui::VisualTestContext| {
        shell.read_with(vcx, |shell, _| {
            shell.sent_goal_actions().last().map(|(_, p)| p.clone())
        })
    };

    // The strip's actions for a blocked goal, and the field for an answer.
    assert!(shown(vcx, "ask-s1-goal-resume"), "Resume");
    assert!(shown(vcx, "ask-s1-goal-edit"), "Edit");
    assert!(shown(vcx, "ask-s1-goal-clear"), "Clear");
    assert!(shown(vcx, "ask-s1-goal-field"), "the answer's field");
    assert!(
        !shown(vcx, "ask-s1-goal-pause"),
        "a blocked goal has no Pause"
    );

    click(vcx, "ask-s1-goal-resume");
    let resume = sent(vcx).expect("Resume sent");
    assert_eq!(resume["action"], "resume");
    assert_eq!(resume["chatId"], "s1");
    assert_eq!(resume["targetDeviceId"], "dev");

    // An answer: the primary turns into Send and resume.
    shell.update(vcx, |shell, cx| {
        shell.type_in_goal_card("s1", "The key is in .env", cx)
    });
    assert!(!shown(vcx, "ask-s1-goal-resume"));
    click(vcx, "ask-s1-goal-answer");
    assert_eq!(
        sent(vcx).unwrap(),
        serde_json::json!({
            "action": "answer", "answer": "The key is in .env",
            "chatId": "s1", "targetDeviceId": "dev",
        })
    );

    // Edit: the field takes the objective, Save sends it, Cancel leaves.
    shell.update(vcx, |shell, cx| shell.type_in_goal_card("s1", "", cx));
    click(vcx, "ask-s1-goal-edit");
    assert!(shown(vcx, "ask-s1-goal-cancel"));
    shell.update(vcx, |shell, cx| {
        shell.type_in_goal_card("s1", "Import the CSVs and the XLSX", cx)
    });
    click(vcx, "ask-s1-goal-save");
    let edit = sent(vcx).unwrap();
    assert_eq!(edit["action"], "edit");
    assert_eq!(edit["objective"], "Import the CSVs and the XLSX");
    click(vcx, "ask-s1-goal-cancel");
    assert!(shown(vcx, "ask-s1-goal-edit"));

    click(vcx, "ask-s1-goal-clear");
    assert_eq!(sent(vcx).unwrap()["action"], "clear");
    let count = shell.read_with(vcx, |shell, _| shell.sent_goal_actions().len());
    assert_eq!(count, 4, "Edit and Cancel send nothing");

    // The host resumed the goal: the row no longer asks, the item leaves.
    state.update(vcx, |s, cx| {
        s.apply_sessions(vec![row(None)]);
        cx.notify();
    });
    assert!(!shown(vcx, "ask-s1-goal-resume"));
}

#[gpui::test]
fn a_routine_question_of_every_kind_is_answered_in_its_needs_you_card(
    cx: &mut gpui::TestAppContext,
) {
    use cypher_doc::{MessagePart, MessageRole, SessionCommandEntry, SessionCommandStatus};
    use cypher_proto::{RunOutcome, RunRecord, SessionStatus, UserInputQuestion};
    let ui = tempfile::tempdir().unwrap().keep();
    cx.update(|cx| {
        gpui_tokio::init(cx);
        cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
        crate::widgets::text_input::init(cx);
        crate::terminal::panel::init(cx);
        cx.set_reduce_motion(true);
    });
    UiSettings {
        window_mode: crate::prefs::WindowMode::Botboard,
        botboard_bot: Some("bob".into()),
        ..Default::default()
    }
    .save(&ui)
    .unwrap();
    let state = cx.new(|_| AppState::new());
    let boot = EngineBootConfig {
        data_dir: ui.clone(),
        ipc_socket: cypher_env::ipc_socket(&ui).unwrap(),
        edge_url: "http://127.0.0.1:1".into(),
        edge_token: None,
        org_id: None,
        workos_client_id: None,
        default_harness: cypher_proto::HarnessId::Mock,
    };
    let (shell, vcx) = cx.add_window_view({
        let state = state.clone();
        move |_, cx| Shell::new(state, boot, ui, cx)
    });

    // The routine's run is under way in its hidden thread, which asks.
    let mut thread = test_chat("t1", false);
    thread.title = Some("Morning brief".into());
    thread.bot = Some(cypher_proto::BotChat::thread(
        "bob",
        cypher_proto::BotOrigin::Routine,
        cypher_proto::BotThread::Routine {
            routine_id: "r".into(),
        },
    ));
    let mut routine = crate::test_fixtures::bot_routine("r", "bob");
    routine.name = "Morning brief".into();
    routine.last_run = Some(RunRecord {
        at: 0,
        ended_at: None,
        outcome: RunOutcome::Running,
        summary: None,
        chat_id: Some("t1".into()),
        manual: false,
    });
    let asking = |asking: bool| cypher_proto::Session {
        chat_id: "t1".into(),
        device_id: "dev".into(),
        status: if asking {
            SessionStatus::AwaitingInput
        } else {
            SessionStatus::Idle
        },
        updated_at: Utc::now(),
        asking: asking.then(|| cypher_proto::SessionAsk {
            request_id: "r".into(),
            asked_at: 0,
            permission: None,
            tone: None,
            asked_by: None,
            from_chat_id: None,
            goal: None,
        }),
        ..crate::test_fixtures::session()
    };
    state.update(vcx, |s, cx| {
        s.connection = ConnectionStatus::Ready;
        s.workspace_scope = Some(WorkspaceScope::Local);
        s.auth = Some(AuthState::SignedOut);
        s.local_device_id = Some("dev".into());
        s.apply_bots(vec![test_bot("bob")]);
        s.apply_chats(vec![test_chat("a", false), test_bot_chat("bob"), thread]);
        s.apply_sessions(vec![asking(true)]);
        s.apply_bot_records(cypher_proto::BotRecords {
            routines: vec![routine],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    let draw = |vcx: &mut gpui::VisualTestContext| {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    };
    shell.update(vcx, |shell, cx| {
        shell.pages.setup_dismissed = true;
        shell.open_bot("bob", cx);
        shell.open_panel(PanelItem::NeedsYou, cx);
    });
    draw(vcx);

    let q = |id: &str, header: &str, text: &str, options: &[&str], multi: bool| UserInputQuestion {
        id: id.into(),
        header: header.into(),
        question: text.into(),
        options: options.iter().map(|o| o.to_string()).collect(),
        multi_select: multi,
        permission: None,
        asked_by: None,
    };
    // The thread's transcript with `request` open (or resolved).
    let ask = |vcx: &mut gpui::VisualTestContext,
               request: &str,
               questions: Vec<UserInputQuestion>,
               resolved: bool,
               commands: Vec<SessionCommandEntry>| {
        let entry = cypher_doc::SessionMessageEntry {
            id: format!("m-{request}"),
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Input {
                id: format!("in-{request}"),
                request_id: request.into(),
                questions,
                resolved,
                answers: None,
            }],
            ..crate::test_fixtures::entry()
        };
        shell.update(vcx, |shell, cx| {
            shell.seed_needs_peek("t1", vec![entry], commands, cx)
        });
        draw(vcx);
    };
    let click = |vcx: &mut gpui::VisualTestContext, id: &'static str| {
        draw(vcx);
        let bounds = vcx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("{id} is on the card"));
        vcx.simulate_click(bounds.center(), gpui::Modifiers::none());
        draw(vcx);
    };
    let shown = |vcx: &mut gpui::VisualTestContext, id: &'static str| {
        draw(vcx);
        vcx.debug_bounds(id).is_some()
    };
    let sent = |vcx: &mut gpui::VisualTestContext| {
        shell.read_with(vcx, |shell, _| {
            shell
                .sent_card_answers()
                .last()
                .map(|(chat, request, answers)| {
                    let labels: Vec<Vec<String>> =
                        answers.iter().map(|a| a.labels.clone()).collect();
                    (chat.clone(), request.clone(), labels)
                })
        })
    };
    let page = |vcx: &mut gpui::VisualTestContext| {
        shell.read_with(vcx, |shell, _| shell.card_question_page("t1"))
    };
    let custom = crate::composer::ASK_USER_CUSTOM_OPTION;

    // 1. One pick: the answers are buttons, a click answers.
    ask(
        vcx,
        "r1",
        vec![q(
            "c",
            "Colour",
            "Which colour?",
            &["Blue", "Red", custom],
            false,
        )],
        false,
        vec![],
    );
    assert!(shown(vcx, "ask-t1-option-2"), "the write-your-own row");
    assert!(!shown(vcx, "ask-t1-submit"), "a pick answers");
    click(vcx, "ask-t1-option-0");
    assert_eq!(
        sent(vcx),
        Some(("t1".into(), "r1".into(), vec![vec!["Blue".into()]]))
    );

    // 2. The comment after it: the pick, a field, Skip and Send.
    ask(
        vcx,
        "r2",
        vec![q(
            "c2",
            "Optional comment",
            "Which colour?\n\nSelected option:\n- Blue",
            &[],
            false,
        )],
        false,
        vec![],
    );
    assert!(shown(vcx, "ask-t1-field"));
    assert!(shown(vcx, "ask-t1-skip"));
    shell.update(vcx, |shell, cx| {
        shell.type_in_card("t1", "like the sky", cx)
    });
    click(vcx, "ask-t1-submit");
    assert_eq!(
        sent(vcx),
        Some(("t1".into(), "r2".into(), vec![vec!["like the sky".into()]]))
    );
    // Skipped, it answers blank (never a cancel, which drops the pick).
    ask(
        vcx,
        "r2b",
        vec![q(
            "c2",
            "Optional comment",
            "Which colour?\n\nSelected option:\n- Red",
            &[],
            false,
        )],
        false,
        vec![],
    );
    click(vcx, "ask-t1-skip");
    assert_eq!(
        sent(vcx),
        Some(("t1".into(), "r2b".into(), vec![vec![String::new()]]))
    );

    // 3. Free text: Submit waits for text; Enter in the field sends it.
    ask(
        vcx,
        "r3",
        vec![q("city", "Your answer", "Which city?", &[], false)],
        false,
        vec![],
    );
    click(vcx, "ask-t1-submit");
    assert_eq!(sent(vcx).map(|s| s.1), Some("r2b".into()), "nothing typed");
    click(vcx, "ask-t1-field");
    vcx.simulate_input("Lisbon");
    vcx.simulate_keystrokes("enter");
    draw(vcx);
    assert_eq!(
        sent(vcx),
        Some(("t1".into(), "r3".into(), vec![vec!["Lisbon".into()]]))
    );

    // 4. Several picks: checkboxes, then Submit.
    ask(
        vcx,
        "r4",
        vec![q(
            "f",
            "Fruit",
            "Which fruit?",
            &["Apple", "Banana", "Cherry"],
            true,
        )],
        false,
        vec![],
    );
    click(vcx, "ask-t1-option-0");
    click(vcx, "ask-t1-option-2");
    assert_eq!(
        sent(vcx).map(|s| s.1),
        Some("r3".into()),
        "a tick sends nothing"
    );
    click(vcx, "ask-t1-submit");
    assert_eq!(
        sent(vcx),
        Some((
            "t1".into(),
            "r4".into(),
            vec![vec!["Apple".into(), "Cherry".into()]]
        ))
    );

    // 5. A batch: one page at a time, Back keeps the picks, every answer
    // goes in one RespondInput.
    let batch = vec![
        q("a", "Colour", "Which colour?", &["Blue", "Red"], false),
        q("b", "Fruit", "Which fruit?", &["Apple", "Cherry"], true),
        q("c", "City", "Which city?", &[], false),
    ];
    ask(vcx, "r5", batch.clone(), false, vec![]);
    assert!(shown(vcx, "ask-t1-step"));
    assert!(!shown(vcx, "ask-t1-back"));
    click(vcx, "ask-t1-option-1");
    assert_eq!(page(vcx), Some(("r5".into(), 1)));
    click(vcx, "ask-t1-option-1");
    click(vcx, "ask-t1-submit");
    assert_eq!(page(vcx), Some(("r5".into(), 2)));
    click(vcx, "ask-t1-back");
    assert_eq!(page(vcx), Some(("r5".into(), 1)));
    click(vcx, "ask-t1-submit");
    shell.update(vcx, |shell, cx| shell.type_in_card("t1", "Lisbon", cx));
    click(vcx, "ask-t1-submit");
    assert_eq!(
        sent(vcx),
        Some((
            "t1".into(),
            "r5".into(),
            vec![
                vec!["Red".into()],
                vec!["Cherry".into()],
                vec!["Lisbon".into()]
            ]
        ))
    );

    // 6. Answered on another device midway: the card lets go of its page.
    ask(vcx, "r6", batch.clone(), false, vec![]);
    click(vcx, "ask-t1-option-0");
    assert_eq!(page(vcx), Some(("r6".into(), 1)));
    ask(vcx, "r6", batch.clone(), true, vec![]);
    assert_eq!(page(vcx), None, "the answered question's card is gone");
    assert!(!shown(vcx, "ask-t1-submit"));
    // Asked again, it starts on its first page.
    ask(vcx, "r7", batch.clone(), false, vec![]);
    assert_eq!(page(vcx), Some(("r7".into(), 0)));
    // The session no longer asks: the item leaves the page.
    state.update(vcx, |s, cx| {
        s.apply_sessions(vec![asking(false)]);
        cx.notify();
    });
    draw(vcx);
    assert!(!shown(vcx, "ask-t1-step"));
    assert_eq!(page(vcx), None);

    // 7. An answer the host turned down: the card says so, in its words.
    state.update(vcx, |s, cx| {
        s.apply_sessions(vec![asking(true)]);
        cx.notify();
    });
    let refused = SessionCommandEntry {
        id: "cmd-8".into(),
        payload: cypher_doc::SessionCommandPayload::RespondInput {
            request_id: "r8".into(),
            answers: vec![],
        },
        issued_by: "dev".into(),
        issued_at: 1,
        based_on: None,
        expires_at: None,
        status: SessionCommandStatus::Rejected,
        resolution: Some("the running turn is no longer waiting on this question".into()),
        sent_at: None,
        dismissed: false,
        author: None,
        forwarded_from: None,
    };
    shell.update(vcx, |shell, _| shell.seed_sent_answer("t1", "r8", "cmd-8"));
    ask(
        vcx,
        "r8",
        vec![q("city", "Your answer", "Which city?", &[], false)],
        false,
        vec![refused],
    );
    assert!(!shown(vcx, "ask-t1-field"), "no field to answer again");
    assert!(shown(vcx, "bot-needs-page"));
    let note = shell.update(vcx, |shell, cx| shell.needs_card_note("t1", cx));
    assert_eq!(
        note.as_deref(),
        Some("No longer waiting: the running turn is no longer waiting on this question")
    );

    // 8. A permission prompt with the policy's card (permission-card-v1
    // row 1): its sections over the same buttons, the fold shut until
    // clicked, titled by its consequence; without a card, today's parse.
    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/permission-card-v1.json"
    ))
    .unwrap();
    let row = |ix: usize| {
        let case = &vectors["cases"][ix];
        let text = case["question"].as_str().unwrap().to_owned();
        UserInputQuestion {
            id: "p".into(),
            header: text.clone(),
            question: text,
            options: serde_json::from_value(case["options"].clone()).unwrap(),
            multi_select: false,
            permission: Some(serde_json::from_value(case["permission"].clone()).unwrap()),
            asked_by: None,
        }
    };
    ask(vcx, "r9", vec![row(0)], false, vec![]);
    assert!(shown(vcx, "ask-t1-card"), "the card's sections");
    assert!(!shown(vcx, "ask-t1-details"), "folded");
    click(vcx, "ask-t1-fold");
    assert!(shown(vcx, "ask-t1-details"), "the full command");
    click(vcx, "ask-t1-fold");
    assert!(!shown(vcx, "ask-t1-details"), "folded again");
    let headline = shell.update(vcx, |shell, cx| shell.needs_card_headline("t1", cx));
    assert_eq!(
        headline.as_deref(),
        Some("将凭据文件 .env 发送至 httpbin.org")
    );
    // The fallback row: no card, the rows of today's parse.
    let fallback = vectors["cases"].as_array().unwrap().len() - 1;
    ask(vcx, "r10", vec![row(fallback)], false, vec![]);
    assert!(!shown(vcx, "ask-t1-card"));
    assert!(!shown(vcx, "ask-t1-fold"));
    let headline = shell.update(vcx, |shell, cx| shell.needs_card_headline("t1", cx));
    assert_eq!(
        headline.as_deref(),
        Some("Run this command outside the sandbox?")
    );

    // 9. The item's glyph (owner's answer, permission-card-3b): a
    // permission request draws its card header's icon from the row's tone,
    // in neutral ink; a question keeps the board's amber question mark.
    let mark = |vcx: &mut gpui::VisualTestContext,
                permission: Option<cypher_proto::PermissionPromptKind>,
                tone: Option<cypher_proto::PermissionTone>| {
        let mut session = asking(true);
        if let Some(ask) = session.asking.as_mut() {
            ask.permission = permission;
            ask.tone = tone;
        }
        state.update(vcx, |s, cx| {
            s.apply_sessions(vec![session]);
            cx.notify();
        });
        shell
            .update(vcx, |shell, cx| shell.needs_item_marks(cx))
            .into_iter()
            .find(|(key, _, _)| key == "ask-t1")
            .map(|(_, glyph, neutral)| (glyph, neutral))
    };
    use cypher_proto::{PermissionPromptKind as Kind, PermissionTone as Tone};
    assert_eq!(
        mark(vcx, Some(Kind::Escalate), Some(Tone::Warning)),
        Some((crate::kit::icons::DANGER_TRIANGLE, true))
    );
    assert_eq!(
        mark(vcx, Some(Kind::Escalate), Some(Tone::Neutral)),
        Some((crate::kit::icons::SHIELD_CHECK, true))
    );
    assert_eq!(
        mark(vcx, Some(Kind::Escalate), None),
        Some((crate::kit::icons::SHIELD_CHECK, true)),
        "an engine before the tone: neutral"
    );
    assert_eq!(
        mark(vcx, None, None),
        Some((crate::kit::icons::QUESTION_CIRCLE, false))
    );
    // The same rule as the card header's icon, from the card itself.
    for case in vectors["cases"].as_array().unwrap() {
        let Some(card) = case["permission"]
            .get("card")
            .filter(|card| !card.is_null())
        else {
            continue;
        };
        let card: cypher_proto::PermissionCard = serde_json::from_value(card.clone()).unwrap();
        assert_eq!(
            card.tone().name(),
            case["lines"]["en"]["tone"].as_str().unwrap(),
            "{}",
            case["name"]
        );
    }
}

/// Post-migration chat switching: applying `MigrateBotReply` closes any stale
/// binding to `previous_chat_id`, switches the active board slot and selection
/// to `new_chat_id`, carries over any unsent composer draft, survives an
/// intervening pre-sync chats frame without snapping back, renders a
/// `HostTransfer` divider once segments arrive, and surfaces non-fatal warnings.
#[gpui::test]
fn bot_migration_switches_chat_carries_draft_and_surfaces_warnings(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, old_sid) = workspace_board(cx);
    let old_composer =
        shell.read_with(vcx, |shell, _| shell.tiles.slots[&old_sid].composer.clone());
    old_composer.update(vcx, |composer, cx| {
        composer.seed_draft("bob-chat", "pick up on new host".into(), cx);
    });

    let mut moved_bot = test_bot("bob");
    moved_bot.host_device_id = "linux-b".into();
    moved_bot.chat_id = "bob-chat-new".into();
    let reply = cypher_proto::MigrateBotReply {
        bot: moved_bot.clone(),
        previous_host_device_id: "dev".into(),
        previous_chat_id: "bob-chat".into(),
        new_chat_id: "bob-chat-new".into(),
        warnings: vec!["Selected project grants (Billing) live on another host device.".into()],
    };

    shell.update(vcx, |shell, cx| shell.apply_bot_migration(reply, cx));
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Active board chat and main selection switched cleanly to new_chat_id;
    // the closed previous_chat_id slot was disposed, not kept.
    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("bob-chat-new"));
    assert!(shell.read_with(vcx, |shell, _| !shell.tiles.slots.contains_key(&old_sid)));
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    assert_eq!(
        state.read_with(vcx, |s, _| s.selected_chat.clone()),
        Some("bob-chat-new".into())
    );
    assert_eq!(
        state.read_with(vcx, |s, _| s
            .bots
            .iter()
            .find(|b| b.id == "bob")
            .map(|b| (b.host_device_id.clone(), b.chat_id.clone()))),
        Some(("linux-b".into(), "bob-chat-new".into()))
    );

    // Unsent composer draft moved to the new topic chat; warnings surfaced.
    let (new_composer, transcript) = shell.read_with(vcx, |shell, _| {
        let slot = &shell.tiles.slots[&shell.board.slot.unwrap()];
        (slot.composer.clone(), slot.transcript.clone())
    });
    assert_eq!(
        new_composer.read_with(vcx, |c, cx| c.current_draft(cx)),
        "pick up on new host"
    );
    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.board.migration_warnings.clone()),
        Some((
            "bob".into(),
            vec!["Selected project grants (Billing) live on another host device.".into()]
        ))
    );

    // An unrelated pre-sync WatchChats snapshot (before bob-chat-new lands)
    // must not snap the board back to the closed previous_chat_id.
    state.update(vcx, |s, cx| {
        s.apply_chats(vec![test_chat("a", false), topic_chat("bob-chat", true)]);
        cx.notify();
    });
    vcx.run_until_parked();
    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("bob-chat-new"));

    // Once the synced chats and HostTransfer segments arrive, the transcript
    // renders only the current HostTransfer divider (no inline archived card).
    state.update(vcx, |s, cx| {
        let mut new_chat = topic_chat("bob-chat-new", false);
        new_chat.device_id = "linux-b".into();
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("bob-chat", true),
            new_chat,
        ]);
        let mut moved_seg = topic_row("bob-chat-new", 2, "open");
        moved_seg.reason = cypher_proto::SegmentReason::HostTransfer;
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![topic_row("bob-chat", 1, "closed"), moved_seg],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let ids = row_ids(&transcript, vcx);
    assert_eq!(
        ids.get(..1),
        Some(&["topic-divider:bob-chat-new".to_string()][..]),
        "{ids:?}"
    );
    assert!(
        ids.iter().all(|id| !id.starts_with("topic-card:")),
        "live transcript never prepends historical topic cards: {ids:?}"
    );
}

/// Opening the edit-workspace dialog and stepping into the migration sub-view
/// reflects offline current-host status and returns cleanly to Settings.
#[gpui::test]
fn bot_dialog_migration_subview_opens_and_closes_cleanly(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    let now = chrono::Utc::now();
    state.update(vcx, |s, cx| {
        s.local_device_id = Some("linux-b".into());
        s.apply_devices(vec![
            cypher_proto::Device {
                id: "dev".into(),
                name: "Old Mac".into(),
                platform: "macos".into(),
                // Stale heartbeat => current host is offline.
                last_seen_at: Some(now - chrono::TimeDelta::hours(2)),
                created_at: None,
                version: Some("0.4.16".into()),
            },
            cypher_proto::Device {
                id: "linux-b".into(),
                name: "Linux Box".into(),
                platform: "linux".into(),
                last_seen_at: Some(now),
                created_at: None,
                version: Some("0.4.16".into()),
            },
            cypher_proto::Device {
                id: "phone".into(),
                name: "iPhone".into(),
                platform: "ios".into(),
                last_seen_at: Some(now),
                created_at: None,
                version: Some("0.4.16".into()),
            },
        ]);
        cx.notify();
    });
    vcx.run_until_parked();

    shell.update(vcx, |shell, cx| {
        shell.open_bot_dialog(Some("bob".into()), cx);
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    shell.update(vcx, |shell, cx| shell.open_bot_migrate(cx));
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Migration sub-view pre-selected the online desktop target (not mobile
    // or current host) and flagged offline_required because Old Mac is offline.
    let snapshot = shell.read_with(vcx, |shell, _| {
        let flow = shell.dialogs.bot.as_ref()?.migrate.as_ref()?;
        Some((
            flow.destination.clone(),
            flow.offline_required,
            flow.confirm_offline,
        ))
    });
    assert_eq!(snapshot, Some((Some("linux-b".into()), true, false)));

    // Stepping back returns to workspace settings without closing the dialog.
    shell.update(vcx, |shell, cx| shell.close_bot_migrate(cx));
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(shell.read_with(vcx, |shell, _| {
        shell
            .dialogs
            .bot
            .as_ref()
            .is_some_and(|d| d.migrate.is_none())
    }));
}

/// End-to-end `submit_bot_migrate` over an in-memory RPC service:
/// 1) Destination returns `migrate_bot_offline_host` when local presence still
///    thought the old host was online -> sub-view stays open, strips prefix,
///    and activates the explicit offline-takeover confirmation gate.
/// 2) Owner confirms offline takeover and submits -> sends `MigrateBot` with
///    `targetDeviceId: "linux-b"`, `botId: "bob"`, `forceOffline: true`.
/// 3) Reply closes the dialog, switches active chat to `newChatId`, and
///    surfaces returned non-fatal warnings.
#[gpui::test]
fn bot_migration_rpc_handles_offline_refusal_and_completes_takeover(cx: &mut gpui::TestAppContext) {
    use cypher_rpc::{RpcError, RpcReply, RpcService, methods};
    use std::sync::{Arc, Mutex};

    cx.background_executor.allow_parking();

    struct MigrateStub {
        calls: Mutex<Vec<(String, serde_json::Value)>>,
        handled: std::sync::mpsc::Sender<()>,
    }

    #[async_trait::async_trait]
    impl RpcService for MigrateStub {
        async fn handle(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            if method != methods::MIGRATE_BOT {
                return Err(RpcError::UnknownMethod(method.into()));
            }
            self.calls
                .lock()
                .unwrap()
                .push((method.to_string(), params.clone()));
            let _ = self.handled.send(());
            if !params
                .get("forceOffline")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                return Err(RpcError::Failed(format!(
                    "{}: The current host device is offline. Confirm offline takeover to move this workspace here anyway.",
                    cypher_proto::MIGRATE_BOT_OFFLINE_HOST
                )));
            }
            let mut moved = test_bot("bob");
            moved.host_device_id = "linux-b".into();
            moved.chat_id = "bob-chat-moved".into();
            RpcReply::value(&cypher_proto::MigrateBotReply {
                bot: moved,
                previous_host_device_id: "dev".into(),
                previous_chat_id: "bob-chat".into(),
                new_chat_id: "bob-chat-moved".into(),
                warnings: vec!["Previous host was offline.".into()],
            })
        }
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let (handled_tx, handled_rx) = std::sync::mpsc::channel();
    let stub = Arc::new(MigrateStub {
        calls: Mutex::new(Vec::new()),
        handled: handled_tx,
    });
    let engine = {
        let _guard = rt.enter();
        crate::state::EngineHandle::for_service(stub.clone())
    };

    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    let now = chrono::Utc::now();
    state.update(vcx, |s, cx| {
        s.set_engine_for_test(engine);
        s.local_device_id = Some("linux-b".into());
        s.apply_devices(vec![
            cypher_proto::Device {
                id: "dev".into(),
                name: "Old Mac".into(),
                platform: "macos".into(),
                last_seen_at: Some(now),
                created_at: None,
                version: Some("0.4.16".into()),
            },
            cypher_proto::Device {
                id: "linux-b".into(),
                name: "Linux Box".into(),
                platform: "linux".into(),
                last_seen_at: Some(now),
                created_at: None,
                version: Some("0.4.16".into()),
            },
        ]);
        cx.notify();
    });
    vcx.run_until_parked();

    shell.update(vcx, |shell, cx| {
        shell.open_bot_dialog(Some("bob".into()), cx);
        shell.open_bot_migrate(cx);
        shell.submit_bot_migrate(cx);
    });
    vcx.run_until_parked();
    handled_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("first RPC reached stub");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while shell.read_with(vcx, |shell, _| {
        shell.dialogs.bot.as_ref().is_some_and(|d| d.busy)
    }) {
        vcx.run_until_parked();
        assert!(std::time::Instant::now() < deadline, "first RPC timed out");
        std::thread::yield_now();
    }

    // Server refused with migrate_bot_offline_host -> offline confirmation
    // toggle is now required and internal code prefix is stripped.
    let after_refusal = shell.read_with(vcx, |shell, _| {
        let flow = shell.dialogs.bot.as_ref()?.migrate.as_ref()?;
        Some((
            flow.offline_required,
            flow.confirm_offline,
            flow.error.as_ref().map(|s| s.to_string()),
        ))
    });
    assert_eq!(
        after_refusal,
        Some((
            true,
            false,
            Some(
                "The current host device is offline. Confirm offline takeover to move this workspace here anyway."
                    .into()
            )
        ))
    );

    // Confirm offline takeover and submit again.
    shell.update(vcx, |shell, cx| {
        shell
            .dialogs
            .bot
            .as_mut()
            .unwrap()
            .migrate
            .as_mut()
            .unwrap()
            .confirm_offline = true;
        shell.submit_bot_migrate(cx);
    });
    vcx.run_until_parked();
    handled_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("second RPC reached stub");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while shell.read_with(vcx, |shell, _| shell.dialogs.bot.is_some()) {
        vcx.run_until_parked();
        assert!(std::time::Instant::now() < deadline, "second RPC timed out");
        std::thread::yield_now();
    }
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Dialog closed, active chat switched, warnings surfaced, wire params exact.
    assert!(shell.read_with(vcx, |shell, _| shell.dialogs.bot.is_none()));
    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("bob-chat-moved"));
    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.board.migration_warnings.clone()),
        Some(("bob".into(), vec!["Previous host was offline.".into()]))
    );
    let calls = stub.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0],
        (
            methods::MIGRATE_BOT.to_string(),
            serde_json::json!({
                "targetDeviceId": "linux-b",
                "botId": "bob",
            })
        )
    );
    assert_eq!(
        calls[1],
        (
            methods::MIGRATE_BOT.to_string(),
            serde_json::json!({
                "targetDeviceId": "linux-b",
                "botId": "bob",
                "forceOffline": true,
            })
        )
    );
}

// ---- Parallel Topics Step 3: two-zone sidebar, 2-level spine, detail routing, busy composer ----

fn parallel_segment(
    id: &str,
    seq: u32,
    state: &str,
    title: &str,
    worktree_path: Option<&str>,
) -> cypher_proto::BotSegment {
    let mut val = serde_json::json!({
        "id": id,
        "botId": "bob",
        "chatId": id,
        "seq": seq,
        "state": state,
        "reason": "owner",
        "openedAt": 1_764_230_400_000_i64 + i64::from(seq) * 1_000,
        "title": title,
    });
    if let Some(wt) = worktree_path {
        val["worktreePath"] = serde_json::json!(wt);
    }
    serde_json::from_value(val).unwrap()
}

fn parallel_work(
    id: &str,
    chat_id: &str,
    title: &str,
    state: cypher_proto::WorkState,
    ended_at: Option<i64>,
    last_seen_at: Option<i64>,
) -> cypher_proto::BotWork {
    cypher_proto::BotWork {
        id: id.into(),
        bot_id: "bob".into(),
        chat_id: chat_id.into(),
        title: title.into(),
        state,
        ended_at,
        last_seen_at,
        ..crate::test_fixtures::bot_work(id, "bob")
    }
}

fn parallel_routine(
    id: &str,
    name: &str,
    topic_chat_id: Option<&str>,
    unread_done_at: Option<i64>,
) -> cypher_proto::BotRoutine {
    let mut routine = crate::test_fixtures::bot_routine(id, "bob");
    routine.name = name.into();
    routine.topic_chat_id = topic_chat_id.map(str::to_string);
    if let Some(at) = unread_done_at {
        routine.last_run = Some(cypher_proto::RunRecord {
            at,
            ended_at: Some(at + 1_000),
            outcome: cypher_proto::RunOutcome::Done,
            chat_id: None,
            summary: Some("All checks green.".into()),
            manual: false,
        });
        routine.last_seen_run_at = None;
    }
    routine
}

/// Pure two-zone sidebar projection: Upper Zone (aggregated `Needs you` +
/// `Topics` + shallow 2-level child spine with live/unread `Work` and scoped
/// `Routine`, collapsing completed & seen `Work`) vs Lower Zone (standing
/// `Routines` never duplicating scoped ones, `Projects`, `Connections`).
#[test]
fn parallel_topics_two_zone_sidebar_projection_and_spine_collapse() {
    use cypher_proto::{BotConnection, PeerBot, SpineChildKind, WorkState};
    let now = Utc::now();
    let mut state = AppState::new();
    let mut bob = test_bot("bob");
    bob.chat_id = "t1".into();
    bob.scope = cypher_proto::BotScope {
        projects: cypher_proto::ProjectGrant::All,
        ..Default::default()
    };
    state.apply_bots(vec![bob.clone()]);
    state.apply_spaces(vec![cypher_proto::Space {
        id: "sp-1".into(),
        name: Some("Core".into()),
        ..crate::test_fixtures::space()
    }]);
    state.apply_chats(vec![
        topic_chat("t0", true),
        topic_chat("t1", false),
        topic_chat("t2", false),
    ]);

    let w_live = parallel_work(
        "w-live",
        "t1",
        "Live refactor",
        WorkState::Running,
        None,
        None,
    );
    let w_unread = parallel_work(
        "w-unread",
        "t1",
        "Just finished audit",
        WorkState::Done,
        Some(5_000),
        None,
    );
    let w_seen = parallel_work(
        "w-seen",
        "t1",
        "Old seen plan",
        WorkState::Done,
        Some(4_000),
        Some(4_000),
    );
    let w_plan = parallel_work(
        "w-plan",
        "t2",
        "Proposed migration",
        WorkState::Proposed,
        None,
        None,
    );
    let r_scoped = parallel_routine("r-scoped", "Watch CI", Some("t1"), None);
    let r_standing = parallel_routine("r-standing", "Morning brief", None, Some(6_000));
    let conn = BotConnection {
        id: "conn-1".into(),
        bot_id: "bob".into(),
        peer: PeerBot {
            room_id: "peer-room".into(),
            name: "Ops".into(),
            owner_name: "Dana".into(),
            owner_avatar_url: None,
        },
        reply_mode: cypher_proto::ReplyMode::Auto,
        scope: None,
        created_at: 1_000,
        last_exchange_at: None,
        revoke_requested_at: None,
        revoked_at: None,
        thread_chat_id: None,
    };

    state.apply_bot_records(cypher_proto::BotRecords {
        segments: vec![
            parallel_segment("t0", 1, "closed", "Archived topic", None),
            parallel_segment("t1", 2, "open", "Auth work", Some("/tmp/wt/auth-fix")),
            parallel_segment("t2", 3, "open", "Billing", None),
        ],
        work: vec![w_live, w_unread.clone(), w_seen, w_plan],
        routines: vec![r_scoped, r_standing],
        connections: vec![conn],
        ..Default::default()
    });

    let proj = bots::project_two_zone_sidebar(&state, &bob, "t1", None, now);

    // Upper Zone: open topics only (no archived t0), distinct palette colours,
    // worktree chip extracted, 2-level spine shows live/unread work + scoped routine
    // and excludes completed & seen work.
    let topic_ids: Vec<&str> = proj
        .open_topics
        .iter()
        .map(|t| t.chat_id.as_str())
        .collect();
    assert_eq!(topic_ids.len(), 2);
    assert!(topic_ids.contains(&"t1") && topic_ids.contains(&"t2"));
    let t1 = proj.open_topics.iter().find(|t| t.chat_id == "t1").unwrap();
    let t2 = proj.open_topics.iter().find(|t| t.chat_id == "t2").unwrap();
    assert_ne!(t1.colour_index, t2.colour_index);
    assert_eq!(t1.worktree_label.as_deref(), Some("auth-fix"));
    let t1_children: Vec<(SpineChildKind, &str)> = t1
        .children
        .iter()
        .map(|c| (c.kind, c.id.as_str()))
        .collect();
    assert_eq!(
        t1_children,
        vec![
            (SpineChildKind::Work, "w-live"),
            (SpineChildKind::Work, "w-unread"),
            (SpineChildKind::Routine, "r-scoped"),
        ]
    );

    // Aggregated Needs you carries t2's source topic context & colour index.
    assert_eq!(proj.needs.len(), 1);
    assert_eq!(proj.needs[0].topic.topic_chat_id.as_deref(), Some("t2"));
    assert_eq!(proj.needs[0].topic.topic_title.as_deref(), Some("Billing"));
    assert_eq!(
        proj.needs[0].topic.topic_colour_index,
        Some(t2.colour_index)
    );

    // Lower Zone: ONLY standing routines (never duplicating r-scoped), Projects, Connections.
    let standing_ids: Vec<&str> = proj
        .standing_routines
        .iter()
        .map(|r| r.id.as_str())
        .collect();
    assert_eq!(standing_ids, vec!["r-standing"]);
    assert!(cypher_proto::standing_routine_is_unread(
        &proj.standing_routines[0]
    ));
    assert_eq!(proj.project_ids, vec!["sp-1".to_string()]);
    assert_eq!(proj.connection_ids, vec!["conn-1".to_string()]);

    // Marking w-unread as seen collapses it off t1's spine while w-live and r-scoped stay.
    let mut records = state.bot_records.clone();
    records
        .work
        .iter_mut()
        .find(|w| w.id == "w-unread")
        .unwrap()
        .last_seen_at = Some(5_000);
    state.apply_bot_records(records);
    let proj_after = bots::project_two_zone_sidebar(&state, &bob, "t1", None, now);
    let t1_after = proj_after
        .open_topics
        .iter()
        .find(|t| t.chat_id == "t1")
        .unwrap();
    let t1_after_ids: Vec<&str> = t1_after.children.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(t1_after_ids, vec!["w-live", "r-scoped"]);

    // An untitled open topic (`BotSegment.title == None`) falls back to
    // `Topic {seq}` via `card_title(seg)` even when its underlying `Chat.title`
    // carries the workspace name; once `BotSegment.title` lands, it shows it.
    let mut t3_chat = topic_chat("t3", false);
    t3_chat.title = Some("Bob".into());
    let mut chats_with_t3 = state.chats.clone();
    chats_with_t3.push(t3_chat);
    state.apply_chats(chats_with_t3);
    let mut seg3 = parallel_segment("t3", 3, "open", "", None);
    seg3.title = None;
    let mut records_with_t3 = state.bot_records.clone();
    records_with_t3.segments.push(seg3);
    state.apply_bot_records(records_with_t3.clone());
    let proj_t3 = bots::project_two_zone_sidebar(&state, &bob, "t3", None, now);
    let t3_row = proj_t3
        .open_topics
        .iter()
        .find(|t| t.chat_id == "t3")
        .unwrap();
    assert_eq!(t3_row.title, "Topic 3");

    records_with_t3
        .segments
        .iter_mut()
        .find(|s| s.chat_id == "t3")
        .unwrap()
        .title = Some("Fix Panel Animation".into());
    state.apply_bot_records(records_with_t3);
    let proj_t3_named = bots::project_two_zone_sidebar(&state, &bob, "t3", None, now);
    let t3_named_row = proj_t3_named
        .open_topics
        .iter()
        .find(|t| t.chat_id == "t3")
        .unwrap();
    assert_eq!(t3_named_row.title, "Fix Panel Animation");
}

/// Clicking a child Work or scoped Routine on ANOTHER Topic's spine opens its
/// detail in the Right Detail Panel WITHOUT switching the focused center Topic,
/// and dispatches `markBotWorkSeen` for finished unread Work.
#[gpui::test]
fn clicking_spine_child_opens_detail_without_switching_focused_topic(
    cx: &mut gpui::TestAppContext,
) {
    use bots::PanelItem;
    use cypher_proto::WorkState;
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t1".into();
        s.apply_bots(vec![bob]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t1", false),
            topic_chat("t2", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", "Topic One", None),
                parallel_segment("t2", 2, "open", "Topic Two", None),
            ],
            work: vec![parallel_work(
                "w-t2",
                "t2",
                "Finished T2 plan",
                WorkState::Done,
                Some(9_000),
                None,
            )],
            routines: vec![parallel_routine("r-t2", "T2 watcher", Some("t2"), None)],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("t1"));
    assert!(vcx.debug_bounds("bot-zone-div").is_some());
    assert!(vcx.debug_bounds("bot-topic-t1").is_some());
    assert!(vcx.debug_bounds("bot-topic-t2").is_some());

    shell.update(vcx, |shell, _| {
        shell.board_calls_for_test();
    });

    // Click child Work under non-focused Topic t2.
    let work_bounds = vcx
        .debug_bounds("bot-spine-work-w-t2")
        .expect("t2's unread work on its spine");
    vcx.simulate_click(work_bounds.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.board.panel.clone()),
        Some(PanelItem::WorkItem("w-t2".into()))
    );
    assert_eq!(
        board_chat(&shell, vcx).as_deref(),
        Some("t1"),
        "clicking a child Work must NOT switch the focused center Topic"
    );
    let calls = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    assert!(
        calls.contains(&(
            methods::MUTATE.to_string(),
            serde_json::json!({ "op": "markBotWorkSeen", "workId": "w-t2" })
        )),
        "finished unread Work must dispatch markBotWorkSeen: {calls:?}"
    );

    // Click child scoped Routine under non-focused Topic t2.
    let routine_bounds = vcx
        .debug_bounds("bot-spine-routine-r-t2")
        .expect("t2's scoped routine on its spine");
    vcx.simulate_click(routine_bounds.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.board.panel.clone()),
        Some(PanelItem::Routine("r-t2".into()))
    );
    assert_eq!(
        board_chat(&shell, vcx).as_deref(),
        Some("t1"),
        "clicking a child scoped Routine must NOT switch the focused center Topic"
    );
}

/// Standing routine in Lower Zone shows an unread dot, dispatches
/// `markBotRoutineSeen` on open, and offers "Discuss in new topic" sending
/// `OpenWorkspaceTopic` with `fromRoutineId`.
#[gpui::test]
fn standing_routine_clears_unread_and_discuss_in_new_topic_sends_from_routine_id(
    cx: &mut gpui::TestAppContext,
) {
    use bots::PanelItem;
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    state.update(vcx, |s, cx| {
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![parallel_segment("bob-chat", 1, "open", "Main", None)],
            routines: vec![parallel_routine(
                "r-stand",
                "Daily digest",
                None,
                Some(12_000),
            )],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(
        vcx.debug_bounds("bot-job-unread-r-stand").is_some(),
        "unread indicator dot renders on standing routine"
    );
    shell.update(vcx, |shell, _| {
        shell.board_calls_for_test();
    });

    let row_bounds = vcx
        .debug_bounds("bot-job-r-stand")
        .expect("standing routine row in Lower Zone");
    vcx.simulate_click(row_bounds.center(), Default::default());
    vcx.run_until_parked();
    shell.update(vcx, |shell, _| shell.settle_panel_for_test());
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert_eq!(
        shell.read_with(vcx, |shell, _| shell.board.panel.clone()),
        Some(PanelItem::Routine("r-stand".into()))
    );
    let open_calls = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    assert!(
        open_calls.contains(&(
            methods::MUTATE.to_string(),
            serde_json::json!({ "op": "markBotRoutineSeen", "routineId": "r-stand" })
        )),
        "opening an unread standing routine must dispatch markBotRoutineSeen: {open_calls:?}"
    );

    // Click "Discuss in new topic" in the standing routine detail panel.
    let discuss_bounds = vcx
        .debug_bounds("bot-routine-discuss")
        .expect("Discuss in new topic button on standing routine detail");
    vcx.simulate_click(discuss_bounds.center(), Default::default());
    vcx.run_until_parked();

    let discuss_calls = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    let open_topic = discuss_calls
        .iter()
        .find(|(m, _)| m == methods::OPEN_WORKSPACE_TOPIC)
        .expect("OpenWorkspaceTopic call");
    assert_eq!(open_topic.1["botId"], "bob");
    assert_eq!(open_topic.1["fromRoutineId"], "r-stand");
}

/// Archiving a Topic dispatches `ArchiveWorkspaceTopic`, and when the topic
/// closes and promotes its scoped routine, the routine moves cleanly from the
/// Topic's 2-level spine into Lower Zone `Routines`.
#[gpui::test]
fn archive_topic_promotes_scoped_routine_from_spine_to_lower_zone(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t1".into();
        s.apply_bots(vec![bob]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t1", false),
            topic_chat("t2", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", "Primary", None),
                parallel_segment("t2", 2, "open", "Release watch", None),
            ],
            routines: vec![parallel_routine(
                "r-promo",
                "Check deploy",
                Some("t2"),
                None,
            )],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Before archiving: r-promo lives ONLY on t2's spine, NOT in Lower Zone Routines.
    assert!(vcx.debug_bounds("bot-spine-routine-r-promo").is_some());
    assert!(vcx.debug_bounds("bot-job-r-promo").is_none());

    shell.update(vcx, |shell, cx| {
        shell.board_calls_for_test();
        shell.archive_workspace_topic_ui("bob", "t2", cx);
    });
    vcx.run_until_parked();
    let calls = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    let archive = calls
        .iter()
        .find(|(m, _)| m == methods::ARCHIVE_WORKSPACE_TOPIC)
        .expect("ArchiveWorkspaceTopic call");
    assert_eq!(archive.1["botId"], "bob");
    assert_eq!(archive.1["chatId"], "t2");

    // Host closes t2 and promotes r-promo (`topic_chat_id` cleared).
    state.update(vcx, |s, cx| {
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t1", false),
            topic_chat("t2", true),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", "Primary", None),
                parallel_segment("t2", 2, "closed", "Release watch", None),
            ],
            routines: vec![parallel_routine("r-promo", "Check deploy", None, None)],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(
        vcx.debug_bounds("bot-spine-routine-r-promo").is_none(),
        "archived topic spine is gone"
    );
    assert!(
        vcx.debug_bounds("bot-job-r-promo").is_some(),
        "promoted routine now lives in Lower Zone Routines"
    );
}

/// Clicking Archive immediately hides the topic and switches focus to the
/// highest-priority remaining open topic BEFORE the RPC returns; after the RPC
/// succeeds (before `bot_records.segments` syncs `Closed`) the row stays hidden
/// with zero flash-back, and auto-cleans once segments converge.
#[gpui::test]
fn archive_topic_optimistic_hide_focus_switch_and_no_flashback_until_synced(
    cx: &mut gpui::TestAppContext,
) {
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t2".into();
        s.apply_bots(vec![bob]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t1", false),
            topic_chat("t2", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", "Primary", None),
                parallel_segment("t2", 2, "open", "Current Topic", None),
            ],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bot-topic-t1").is_some());
    assert!(vcx.debug_bounds("bot-topic-t2").is_some());

    // Defer board_call replies so we can inspect true in-flight UI state.
    shell.update(vcx, |shell, cx| {
        shell.board.defer_board_calls = true;
        shell.archive_workspace_topic_ui("bob", "t2", cx);
        // Duplicate click while in-flight is ignored.
        shell.archive_workspace_topic_ui("bob", "t2", cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Immediately before RPC returns: t2 is hidden, focus switched to t1, and
    // only one ArchiveWorkspaceTopic RPC was sent.
    assert!(
        vcx.debug_bounds("bot-topic-t2").is_none(),
        "t2 must disappear immediately before RPC returns"
    );
    assert!(vcx.debug_bounds("bot-topic-t1").is_some());
    shell.read_with(vcx, |shell, cx| {
        assert_eq!(shell.focused_topic_chat("bob", cx).as_deref(), Some("t1"));
        assert_eq!(shell.board_chat(), Some("t1"));
        assert_eq!(shell.board.deferred_calls.len(), 1);
    });

    // Resolve RPC with Ok(reply), WITHOUT updating bot_records.segments yet.
    shell.update(vcx, |shell, cx| {
        let (method, params, done) = shell
            .board
            .deferred_calls
            .pop_front()
            .expect("deferred archive call");
        assert_eq!(method, methods::ARCHIVE_WORKSPACE_TOPIC);
        assert_eq!(params["chatId"], "t2");
        let reply = serde_json::to_value(cypher_proto::ArchiveWorkspaceTopicReply {
            closed_chat_id: "t2".into(),
            promoted_routine_ids: vec![],
            primary_chat_id: Some("t1".into()),
        })
        .unwrap();
        done(shell, Ok(reply), cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Still hidden (no flash-back!) while bot_records.segments lags behind.
    assert!(
        vcx.debug_bounds("bot-topic-t2").is_none(),
        "t2 must NOT flash back between RPC reply and segment sync"
    );
    shell.read_with(vcx, |shell, _| {
        assert!(shell.is_topic_archiving("t2"));
    });

    // Once bot_records.segments syncs t2 as Closed, optimistic state auto-cleans.
    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t1".into();
        s.apply_bots(vec![bob]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", "Primary", None),
                parallel_segment("t2", 2, "closed", "Current Topic", None),
            ],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bot-topic-t2").is_none());
    shell.read_with(vcx, |shell, _| {
        assert!(
            !shell.is_topic_archiving("t2"),
            "optimistic entry must be pruned once segments converge to Closed"
        );
    });
}

/// When `ArchiveWorkspaceTopic` returns an error, Desktop rolls back the
/// optimistic hide, restores focus and beside split (if the user hasn't
/// manually switched away), and displays an error notice.
#[gpui::test]
fn archive_topic_optimistic_rollback_on_rpc_error(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t2".into();
        s.apply_bots(vec![bob]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t1", false),
            topic_chat("t2", false),
            topic_chat("t3", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", "Topic 1", None),
                parallel_segment("t2", 2, "open", "Topic 2", None),
                parallel_segment("t3", 3, "open", "Topic 3", None),
            ],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Open t3 beside t2, then archive focused t2 with deferred RPC.
    shell.update(vcx, |shell, cx| {
        shell.open_topic_beside("bob", "t3", cx);
        shell.board.defer_board_calls = true;
        shell.archive_workspace_topic_ui("bob", "t2", cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bot-topic-t2").is_none());
    shell.read_with(vcx, |shell, cx| {
        // t3 has higher seq than t1, so host-priority switch picks t3.
        assert_eq!(shell.focused_topic_chat("bob", cx).as_deref(), Some("t3"));
    });

    // Fail the RPC -> t2 reappears, focus restores to t2, notice is set.
    shell.update(vcx, |shell, cx| {
        let (_, _, done) = shell
            .board
            .deferred_calls
            .pop_front()
            .expect("deferred archive call");
        done(
            shell,
            Err(super::bots::CallError::Failed("Host offline".into())),
            cx,
        );
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(
        vcx.debug_bounds("bot-topic-t2").is_some(),
        "failed archive must restore t2 in sidebar"
    );
    shell.read_with(vcx, |shell, cx| {
        assert!(!shell.is_topic_archiving("t2"));
        assert_eq!(shell.focused_topic_chat("bob", cx).as_deref(), Some("t2"));
        assert!(
            shell
                .sidebar
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("Host offline")),
            "sidebar notice should surface archive failure: {:?}",
            shell.sidebar.notice
        );
    });
}

/// Rapidly archiving multiple topics back-to-back works without blocking,
/// keeps focus on the remaining open topic even when replies arrive out of
/// order, and archiving the final open topic adopts the host's replacement.
#[gpui::test]
fn archive_topic_rapid_consecutive_archives_and_last_topic_replacement(
    cx: &mut gpui::TestAppContext,
) {
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t3".into();
        s.apply_bots(vec![bob]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t1", false),
            topic_chat("t2", false),
            topic_chat("t3", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", "Topic 1", None),
                parallel_segment("t2", 2, "open", "Topic 2", None),
                parallel_segment("t3", 3, "open", "Topic 3", None),
            ],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Rapidly archive t3, then immediately t2 while both RPCs are still in flight.
    shell.update(vcx, |shell, cx| {
        shell.board.defer_board_calls = true;
        shell.archive_workspace_topic_ui("bob", "t3", cx);
        shell.archive_workspace_topic_ui("bob", "t2", cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bot-topic-t3").is_none());
    assert!(vcx.debug_bounds("bot-topic-t2").is_none());
    assert!(vcx.debug_bounds("bot-topic-t1").is_some());
    shell.read_with(vcx, |shell, cx| {
        assert_eq!(shell.focused_topic_chat("bob", cx).as_deref(), Some("t1"));
        assert_eq!(shell.board.deferred_calls.len(), 2);
    });

    // Complete first RPC (t3 -> primary t2): MUST NOT bounce focus back to t2
    // because t2 is already optimistically archiving!
    shell.update(vcx, |shell, cx| {
        let (_, _, done_t3) = shell.board.deferred_calls.pop_front().unwrap();
        let reply_t3 = serde_json::to_value(cypher_proto::ArchiveWorkspaceTopicReply {
            closed_chat_id: "t3".into(),
            promoted_routine_ids: vec![],
            primary_chat_id: Some("t2".into()),
        })
        .unwrap();
        done_t3(shell, Ok(reply_t3), cx);
    });
    vcx.run_until_parked();
    shell.read_with(vcx, |shell, cx| {
        assert_eq!(
            shell.focused_topic_chat("bob", cx).as_deref(),
            Some("t1"),
            "stale primary t2 from earlier RPC must not override active focus t1"
        );
    });

    // Complete second RPC (t2 -> primary t1).
    shell.update(vcx, |shell, cx| {
        let (_, _, done_t2) = shell.board.deferred_calls.pop_front().unwrap();
        let reply_t2 = serde_json::to_value(cypher_proto::ArchiveWorkspaceTopicReply {
            closed_chat_id: "t2".into(),
            promoted_routine_ids: vec![],
            primary_chat_id: Some("t1".into()),
        })
        .unwrap();
        done_t2(shell, Ok(reply_t2), cx);
    });
    vcx.run_until_parked();

    // Now archive the LAST remaining open topic (t1): shows transition placeholder,
    // then immediately adopts replacement `t4` when the RPC replies.
    shell.update(vcx, |shell, cx| {
        shell.archive_workspace_topic_ui("bob", "t1", cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bot-topic-t1").is_none());
    assert!(
        vcx.debug_bounds("botboard-archiving-last-topic").is_some(),
        "archiving last open topic should render clean transition placeholder"
    );

    shell.update(vcx, |shell, cx| {
        let (_, _, done_t1) = shell.board.deferred_calls.pop_front().unwrap();
        let reply_t1 = serde_json::to_value(cypher_proto::ArchiveWorkspaceTopicReply {
            closed_chat_id: "t1".into(),
            promoted_routine_ids: vec![],
            primary_chat_id: Some("t4".into()),
        })
        .unwrap();
        done_t1(shell, Ok(reply_t1), cx);
    });
    vcx.run_until_parked();
    shell.read_with(vcx, |shell, cx| {
        assert_eq!(shell.focused_topic_chat("bob", cx).as_deref(), Some("t4"));
        assert!(shell.chat_expected("t4"));
    });
}

/// Instant Topic switching preserves per-Topic draft text via `kept.rs` and
/// dispatches `FocusWorkspaceTopic` so `Bot.chatId` stays synced.
#[gpui::test]
fn switching_open_topics_preserves_per_topic_drafts_and_syncs_focus(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t1".into();
        s.apply_bots(vec![bob]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t1", false),
            topic_chat("t2", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", "Topic One", None),
                parallel_segment("t2", 2, "open", "Topic Two", None),
            ],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let c1 = shell.read_with(vcx, |s, _| {
        s.tiles.slots[&s.board.slot.unwrap()].composer.clone()
    });
    c1.update(vcx, |c, cx| c.seed_draft("t1", "draft in t1".into(), cx));
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    shell.update(vcx, |shell, _| {
        shell.board_calls_for_test();
    });

    // Click Topic Two in sidebar.
    let t2_bounds = vcx.debug_bounds("bot-topic-t2").expect("topic t2 row");
    vcx.simulate_click(t2_bounds.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("t2"));
    let focus_calls = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    let focus = focus_calls
        .iter()
        .find(|(m, _)| m == methods::FOCUS_WORKSPACE_TOPIC)
        .expect("FocusWorkspaceTopic call");
    assert_eq!(focus.1["botId"], "bob");
    assert_eq!(focus.1["chatId"], "t2");

    let c2 = shell.read_with(vcx, |s, _| {
        s.tiles.slots[&s.board.slot.unwrap()].composer.clone()
    });
    assert_eq!(
        c2.read_with(vcx, |c, cx| c.current_draft(cx)),
        "",
        "switching between open topics must not overwrite t2's draft with t1's"
    );
    c2.update(vcx, |c, cx| c.seed_draft("t2", "draft in t2".into(), cx));
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Switch back to Topic One: its slot came straight from kept.rs with draft intact.
    let t1_bounds = vcx.debug_bounds("bot-topic-t1").expect("topic t1 row");
    vcx.simulate_click(t1_bounds.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("t1"));
    let c1_back = shell.read_with(vcx, |s, _| {
        s.tiles.slots[&s.board.slot.unwrap()].composer.clone()
    });
    assert_eq!(
        c1_back.read_with(vcx, |c, cx| c.current_draft(cx)),
        "draft in t1"
    );
}

/// While the focused Topic is `Working`, the composer renders a quiet 1-click
/// "New topic" button: clicking with a non-empty draft sends it as
/// `OpenWorkspaceTopicRequest.prompt` and clears the old draft; clicking while
/// empty opens a fresh empty Topic.
#[gpui::test]
fn busy_composer_new_topic_sends_draft_and_clears_or_opens_empty(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, sid) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    // Idle topic: busy "New topic" button is NOT shown.
    assert!(vcx.debug_bounds("composer-new-topic").is_none());

    // Mark focused topic `bob-chat` as actively Running (`Working`).
    state.update(vcx, |s, cx| {
        s.apply_sessions(vec![cypher_proto::Session {
            chat_id: "bob-chat".into(),
            status: cypher_proto::SessionStatus::Working,
            started_at: Some(Utc::now()),
            updated_at: Utc::now(),
            ..crate::test_fixtures::session()
        }]);
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let composer = shell.read_with(vcx, |s, _| s.tiles.slots[&sid].composer.clone());
    composer.update(vcx, |c, cx| {
        c.seed_draft("bob-chat", "investigate flaky CI".into(), cx)
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    shell.update(vcx, |shell, _| {
        shell.board_calls_for_test();
        shell.board.call_replies.push_back(Ok(serde_json::json!({
            "segmentId": "seg-new-1",
            "chatId": "t-new-1",
            "seq": 2,
            "colourIndex": 1,
            "openCount": 2
        })));
    });

    let btn = vcx
        .debug_bounds("composer-new-topic")
        .expect("quiet New topic button in busy composer");
    assert!(
        (f32::from(btn.size.height) - 28.0).abs() <= 0.5,
        "New topic hugging button height ({:?}) should match the 28px send circle",
        btn.size.height
    );
    vcx.simulate_click(btn.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Confirmation is required; draft stays intact and no RPC fires before confirming.
    assert!(
        vcx.debug_bounds("board-confirm-dialog").is_some(),
        "busy composer New topic must ask for confirmation"
    );
    assert_eq!(
        composer.read_with(vcx, |c, cx| c.current_draft(cx)),
        "investigate flaky CI",
        "draft must stay intact while confirmation dialog is open"
    );
    assert!(
        shell
            .update(vcx, |shell, _| shell.board_calls_for_test())
            .is_empty(),
        "must not dispatch OpenWorkspaceTopic before confirmation"
    );

    // Cancelling preserves the draft and does not call OpenWorkspaceTopic.
    let cancel = vcx
        .debug_bounds("board-confirm-cancel")
        .expect("Cancel button in confirm dialog");
    vcx.simulate_click(cancel.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("board-confirm-dialog").is_none());
    assert_eq!(
        composer.read_with(vcx, |c, cx| c.current_draft(cx)),
        "investigate flaky CI",
        "cancelling New topic must preserve the draft"
    );
    assert!(
        shell
            .update(vcx, |shell, _| shell.board_calls_for_test())
            .is_empty(),
        "cancelling must not call OpenWorkspaceTopic"
    );

    // Confirming clears the old draft and dispatches OpenWorkspaceTopic with prompt.
    vcx.simulate_click(btn.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let ok = vcx
        .debug_bounds("board-confirm-ok")
        .expect("Confirm button in confirm dialog");
    vcx.simulate_click(ok.center(), Default::default());
    vcx.run_until_parked();

    assert_eq!(
        composer.read_with(vcx, |c, cx| c.current_draft(cx)),
        "",
        "old draft is cleared when handed off to a new parallel topic"
    );
    let calls = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    let call_with_prompt = calls
        .iter()
        .find(|(m, _)| m == methods::OPEN_WORKSPACE_TOPIC)
        .expect("OpenWorkspaceTopic call with draft prompt");
    assert_eq!(call_with_prompt.1["botId"], "bob");
    assert_eq!(call_with_prompt.1["prompt"], "investigate flaky CI");

    // Pressing Cmd+Enter (Ctrl+Enter on non-macOS) inside the focused composer
    // asks for confirmation before handing off the current draft.
    shell.update(vcx, |shell, cx| {
        shell.focus_workspace_topic_ui("bob", "bob-chat", cx);
        shell.board_calls_for_test();
        shell.board.call_replies.push_back(Ok(serde_json::json!({
            "segmentId": "seg-new-kbd",
            "chatId": "t-new-kbd",
            "seq": 3,
            "colourIndex": 2,
            "openCount": 3
        })));
    });
    composer.update(vcx, |c, cx| {
        c.seed_draft("bob-chat", "via cmd enter".into(), cx)
    });
    vcx.update(|window, cx| {
        composer.focus_handle(cx).focus(window, cx);
        window.refresh();
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("board-confirm-dialog").is_some(),
        "Cmd+Enter must open the confirmation dialog"
    );
    assert_eq!(
        composer.read_with(vcx, |c, cx| c.current_draft(cx)),
        "via cmd enter",
        "Cmd+Enter keeps the draft until confirmed"
    );
    let ok_kbd = vcx
        .debug_bounds("board-confirm-ok")
        .expect("Confirm button after Cmd+Enter");
    vcx.simulate_click(ok_kbd.center(), Default::default());
    vcx.run_until_parked();
    assert_eq!(
        composer.read_with(vcx, |c, cx| c.current_draft(cx)),
        "",
        "Cmd+Enter clears the draft after confirming handoff to a new topic"
    );
    let calls_kbd = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    let call_kbd = calls_kbd
        .iter()
        .find(|(m, _)| m == methods::OPEN_WORKSPACE_TOPIC)
        .expect("OpenWorkspaceTopic call from Cmd+Enter");
    assert_eq!(call_kbd.1["botId"], "bob");
    assert_eq!(call_kbd.1["prompt"], "via cmd enter");

    // Clicking again while focused on a working topic with an empty draft asks
    // for confirmation, then opens a fresh empty Topic (no prompt field).
    shell.update(vcx, |shell, cx| {
        shell.focus_workspace_topic_ui("bob", "bob-chat", cx);
        shell.board_calls_for_test();
        shell.board.call_replies.push_back(Ok(serde_json::json!({
            "segmentId": "seg-new-2",
            "chatId": "t-new-2",
            "seq": 4,
            "colourIndex": 3,
            "openCount": 4
        })));
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let btn_empty = vcx
        .debug_bounds("composer-new-topic")
        .expect("New topic button still shown while working");
    vcx.simulate_click(btn_empty.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let ok_empty = vcx
        .debug_bounds("board-confirm-ok")
        .expect("Confirm button for empty New topic");
    vcx.simulate_click(ok_empty.center(), Default::default());
    vcx.run_until_parked();

    let calls2 = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    let call_empty = calls2
        .iter()
        .find(|(m, _)| m == methods::OPEN_WORKSPACE_TOPIC)
        .expect("OpenWorkspaceTopic call without prompt");
    assert_eq!(call_empty.1["botId"], "bob");
    assert!(call_empty.1.get("prompt").is_none());
}

/// History panel's archived topics and cross-topic `Work` filter keep past
/// plans browsable after completed & seen Work collapses off Topic spines.
#[test]
fn history_lists_archived_topics_and_filters_work_across_topics() {
    use cypher_proto::WorkState;
    let segments = vec![
        parallel_segment("t1", 1, "closed", "Release prep", None),
        parallel_segment("t2", 2, "open", "Billing", None),
        parallel_segment("t3", 3, "closed", "Docs audit", None),
    ];
    let archived: Vec<&str> = bots::history::archived_topics(&segments, "bob")
        .into_iter()
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(archived, vec!["t3", "t1"]);

    let works = vec![
        parallel_work(
            "w1",
            "t1",
            "Cut release tag",
            WorkState::Done,
            Some(100),
            Some(100),
        ),
        parallel_work(
            "w2",
            "t2",
            "Fix Stripe webhook",
            WorkState::Running,
            None,
            None,
        ),
        parallel_work(
            "w3",
            "t3",
            "Refresh README",
            WorkState::Done,
            Some(200),
            Some(200),
        ),
    ];
    let all: Vec<&str> = bots::history::filter_history_work(&works, &segments, "bob", "")
        .into_iter()
        .map(|w| w.id.as_str())
        .collect();
    assert_eq!(all.len(), 3);
    let filtered: Vec<&str> =
        bots::history::filter_history_work(&works, &segments, "bob", "billing")
            .into_iter()
            .map(|w| w.id.as_str())
            .collect();
    assert_eq!(filtered, vec!["w2"]);
}

/// Clicking the Topics sidebar header collapses and expands the section, the
/// header never draws a count badge even at 5+ topics, and the new-topic action
/// is an icon-only `+` button that opens a parallel topic without toggling fold.
#[gpui::test]
fn topics_header_collapses_has_no_count_and_icon_only_new_button(cx: &mut gpui::TestAppContext) {
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t1".into();
        s.apply_bots(vec![bob]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t1", false),
            topic_chat("t2", false),
            topic_chat("t3", false),
            topic_chat("t4", false),
            topic_chat("t5", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", "Topic 1", None),
                parallel_segment("t2", 2, "open", "Topic 2", None),
                parallel_segment("t3", 3, "open", "Topic 3", None),
                parallel_segment("t4", 4, "open", "Topic 4", None),
                parallel_segment("t5", 5, "open", "Topic 5", None),
            ],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(
        vcx.debug_bounds("bot-topics-cap-hint").is_none(),
        "Topics header must not show a count badge"
    );
    let new_bounds = vcx
        .debug_bounds("bot-topics-new")
        .expect("icon-only '+' button on Topics header");
    assert!(
        new_bounds.size.width <= gpui::px(26.0),
        "new-topic button should be icon-only, got width {:?}",
        new_bounds.size.width
    );
    assert!(vcx.debug_bounds("bot-topic-t1").is_some());

    // Clicking the '+' button asks for confirmation without collapsing; confirming
    // dispatches OpenWorkspaceTopic.
    shell.update(vcx, |shell, _| {
        shell.board_calls_for_test();
    });
    vcx.simulate_click(new_bounds.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-topic-t1").is_some());
    assert!(
        vcx.debug_bounds("board-confirm-dialog").is_some(),
        "clicking '+' should ask for confirmation before creating a topic"
    );
    assert!(
        shell
            .update(vcx, |shell, _| shell.board_calls_for_test())
            .is_empty(),
        "clicking '+' must not call OpenWorkspaceTopic before confirmation"
    );
    let ok_plus = vcx
        .debug_bounds("board-confirm-ok")
        .expect("Confirm button after clicking '+'");
    vcx.simulate_click(ok_plus.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("board-confirm-dialog").is_none());
    assert!(vcx.debug_bounds("bot-topic-t1").is_some());
    let calls = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    assert!(
        calls
            .iter()
            .any(|(method, _)| method == cypher_rpc::methods::OPEN_WORKSPACE_TOPIC),
        "confirming '+' should invoke OpenWorkspaceTopic: {calls:?}"
    );

    // Clicking the Topics header folds the topic rows away; clicking again restores them.
    let header_bounds = vcx
        .debug_bounds("bot-topics-header")
        .expect("collapsible Topics header");
    let title_point = gpui::point(
        header_bounds.origin.x + gpui::px(24.0),
        header_bounds.center().y,
    );
    vcx.simulate_click(title_point, Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("bot-topic-t1").is_none(),
        "Topics rows should collapse when clicking the Topics header"
    );

    vcx.simulate_click(title_point, Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("bot-topic-t1").is_some(),
        "Topics rows should expand again when clicking the Topics header"
    );
}

/// Beside Topic, Detail Panel, and Chat Dock share one single right auxiliary
/// slot: opening a Detail Panel or Chat Dock parks the Beside Topic (keeping
/// its live slot and composer draft intact) and restores it when closed;
/// opening a Beside Topic shuts an open Detail Panel; and clicking a non-focused
/// source-topic link in a Detail Panel header switches the left column cleanly.
#[gpui::test]
fn right_slot_mutual_exclusion_parks_and_restores_beside_topic(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    use cypher_proto::WorkState;
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t1".into();
        s.apply_bots(vec![bob]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t1", false),
            topic_chat("t2", false),
            topic_chat("t3", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", "Topic One", None),
                parallel_segment("t2", 2, "open", "Topic Two", None),
                parallel_segment("t3", 3, "open", "Topic Three", None),
            ],
            work: vec![parallel_work(
                "w-t3",
                "t3",
                "Audit cache",
                WorkState::Done,
                Some(9_000),
                None,
            )],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let sid = shell.read_with(vcx, |s, _| s.board.slot.unwrap());

    // 1. Open Topic Two beside Topic One, and type an unsent draft in Topic Two.
    shell.update(vcx, |shell, cx| {
        shell.open_topic_beside("bob", "t2", cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("botboard-beside").is_some());
    let beside_composer = shell.read_with(vcx, |s, _| {
        s.tiles.slots[&s.board.beside_slot.unwrap()]
            .composer
            .clone()
    });
    beside_composer.update(vcx, |c, cx| {
        c.seed_draft("t2", "unsent beside draft".into(), cx)
    });

    // 2. Opening a Detail Panel parks Topic Two instead of showing 3 canvas panes.
    shell.update(vcx, |shell, cx| {
        shell.open_panel(PanelItem::WorkItem("w-t3".into()), cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(
        vcx.debug_bounds("botboard-beside").is_none(),
        "Beside Topic must not stay visible alongside the Detail Panel"
    );
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.panel, Some(PanelItem::WorkItem("w-t3".into())));
        assert_eq!(s.board.beside_topic, None);
        assert_eq!(s.board.beside_parked.as_deref(), Some("t2"));
    });

    // 3. The Detail Panel's source-topic link for non-focused Topic Three
    //    switches the left primary column to Topic Three while keeping the panel open.
    let src_bounds = vcx
        .debug_bounds("bot-work-source-topic-w-t3")
        .expect("clickable source-topic link for non-focused Topic Three");
    vcx.simulate_click(src_bounds.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("t3"));
    assert!(
        vcx.debug_bounds("bot-work-source-topic-w-t3").is_none(),
        "once Topic Three is focused on the left, its source label is plain text"
    );
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.panel, Some(PanelItem::WorkItem("w-t3".into())));
        assert_eq!(s.board.beside_parked.as_deref(), Some("t2"));
    });

    // 4. Closing the Detail Panel (via Esc / close_panel) restores Topic Two
    //    into the right slot with its unsent draft preserved.
    shell.update(vcx, |shell, cx| {
        assert!(shell.close_panel_on_escape(cx));
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(
        vcx.debug_bounds("botboard-beside").is_some(),
        "closing the Detail Panel restores the parked Beside Topic"
    );
    shell.read_with(vcx, |s, cx| {
        assert_eq!(s.board.panel, None);
        assert_eq!(s.board.beside_topic.as_deref(), Some("t2"));
        assert_eq!(s.board.beside_parked, None);
        let c = &s.tiles.slots[&s.board.beside_slot.unwrap()].composer;
        assert_eq!(c.read(cx).current_draft(cx), "unsent beside draft");
    });

    // 5. Layer 1: opening a Workspace global sheet (History / Activity)
    //    floats centered over [Topic Three | Topic Two] WITHOUT disturbing the split,
    //    and Esc dismisses the sheet leaving the 2-Topic split intact.
    shell.update(vcx, |shell, cx| {
        shell.open_history(cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(
        vcx.debug_bounds("bot-workspace-sheet").is_some(),
        "History renders in the centered Workspace global sheet"
    );
    assert!(
        vcx.debug_bounds("botboard-beside").is_some(),
        "Centered global sheet must NOT close or park the underlying 2-Topic split"
    );
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.panel, Some(PanelItem::History));
        assert_eq!(s.board.beside_topic.as_deref(), Some("t2"));
        assert_eq!(s.board.beside_parked, None);
    });

    shell.update(vcx, |shell, cx| {
        assert!(shell.close_panel_on_escape(cx));
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bot-workspace-sheet").is_none());
    assert!(vcx.debug_bounds("botboard-beside").is_some());

    // 6. Layer 3: in 2-Topic split mode, each Topic card owns an independent
    //    in-card Dock (opening Primary's Dock or Beside's Dock keeps both Topics
    //    side by side without parking the sibling Topic).
    let sid_t3 = shell.read_with(vcx, |s, _| s.board.slot.unwrap());
    let sid_t2 = shell.read_with(vcx, |s, _| s.board.beside_slot.unwrap());
    shell.update(vcx, |shell, cx| {
        shell.toggle_dock(sid_t3, cx);
        shell.toggle_dock(sid_t2, cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("botboard-beside").is_some());
    shell.read_with(vcx, |s, _| {
        assert!(s.is_split_board_slot(sid_t3));
        assert!(s.is_split_board_slot(sid_t2));
        assert!(s.tiles.slots[&sid_t3].dock.open);
        assert!(s.tiles.slots[&sid_t2].dock.open);
        assert_eq!(s.board.beside_topic.as_deref(), Some("t2"));
        assert_eq!(s.board.beside_parked, None);
    });

    // Closing the primary Dock via toggle_board_side in split mode toggles ONLY
    // the primary Topic's own Dock, leaving Beside Topic and its Dock untouched.
    shell.update(vcx, |shell, cx| {
        shell.toggle_board_side(sid_t3, cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("botboard-beside").is_some());
    shell.read_with(vcx, |s, _| {
        assert!(!s.tiles.slots[&sid_t3].dock.open);
        assert!(s.tiles.slots[&sid_t2].dock.open);
        assert_eq!(s.board.beside_topic.as_deref(), Some("t2"));
    });

    // Explicit close_topic_beside shuts the split cleanly.
    shell.update(vcx, |shell, cx| {
        shell.close_topic_beside(cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("botboard-beside").is_none());
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.beside_topic, None);
        assert_eq!(s.board.beside_parked, None);
        assert_eq!(s.board.panel, None);
    });

    // 7. Opening a Global Sheet over an open right-column Detail Panel preserves
    //    the right-column panel underneath and restores it on Esc; opening a
    //    Beside Topic shuts an open Detail Panel cleanly.
    let _ = sid;
    shell.update(vcx, |shell, cx| {
        shell.open_panel(PanelItem::WorkItem("w-t3".into()), cx);
        shell.open_panel(PanelItem::Activity, cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bot-workspace-sheet").is_some());
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.panel, Some(PanelItem::Activity));
        assert_eq!(
            s.board.panel_under_sheet,
            Some(PanelItem::WorkItem("w-t3".into()))
        );
    });

    shell.update(vcx, |shell, cx| {
        assert!(shell.close_panel_on_escape(cx));
    });
    vcx.run_until_parked();
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.panel, Some(PanelItem::WorkItem("w-t3".into())));
        assert_eq!(s.board.panel_under_sheet, None);
    });

    shell.update(vcx, |shell, cx| {
        shell.open_topic_beside("bob", "t1", cx);
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("botboard-beside").is_some());
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.panel, None);
        assert_eq!(s.board.beside_topic.as_deref(), Some("t1"));
    });
}

/// Hovering a sidebar topic row must shrink its title in-flow so the beside and
/// archive buttons never overlap long titles (or a worktree sub-line), must keep
/// row height invariant, and must keep both hover buttons clickable without
/// focusing the row.
#[gpui::test]
fn topic_hover_actions_never_overlap_long_titles_or_change_row_height(
    cx: &mut gpui::TestAppContext,
) {
    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    let long_title =
        "A very long parallel topic title that must truncate cleanly before hover buttons appear";

    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t1".into();
        s.apply_bots(vec![bob]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t1", false),
            topic_chat("t2", false),
            topic_chat("t3", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t1", 1, "open", long_title, None),
                parallel_segment("t2", 2, "open", long_title, None),
                parallel_segment(
                    "t3",
                    3,
                    "open",
                    long_title,
                    Some("/tmp/wt/very-long-worktree-branch-name"),
                ),
            ],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    // Resting state: no hover buttons mounted; capture baseline heights and title widths.
    assert!(vcx.debug_bounds("bot-topic-archive-t1").is_none());
    assert!(vcx.debug_bounds("bot-topic-beside-t2").is_none());
    assert!(vcx.debug_bounds("bot-topic-archive-t2").is_none());
    let row_t1_rest = vcx.debug_bounds("bot-topic-t1").expect("t1 row");
    let row_t2_rest = vcx.debug_bounds("bot-topic-t2").expect("t2 row");
    let row_t3_rest = vcx.debug_bounds("bot-topic-t3").expect("t3 row");
    let title_t1_rest = vcx.debug_bounds("bot-topic-title-t1").expect("t1 title");
    let title_t2_rest = vcx.debug_bounds("bot-topic-title-t2").expect("t2 title");
    let title_t3_rest = vcx.debug_bounds("bot-topic-title-t3").expect("t3 title");

    // 1. Hover unfocused topic `t2` (both Open beside + Archive buttons).
    crate::kit::motion::set_hover("bot-topic-t2", true, true);
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let row_t2_hover = vcx.debug_bounds("bot-topic-t2").expect("t2 row hovered");
    let title_t2_hover = vcx
        .debug_bounds("bot-topic-title-t2")
        .expect("t2 title hovered");
    let beside_t2 = vcx
        .debug_bounds("bot-topic-beside-t2")
        .expect("t2 beside button");
    let archive_t2 = vcx
        .debug_bounds("bot-topic-archive-t2")
        .expect("t2 archive button");

    assert!(
        f32::from(title_t2_hover.right()) + 5.0 <= f32::from(beside_t2.left()),
        "t2 title right ({:?}) must sit strictly left of beside button ({:?})",
        title_t2_hover.right(),
        beside_t2.left()
    );
    assert!(
        beside_t2.right() < archive_t2.left(),
        "t2 beside button ({:?}) must sit left of archive button ({:?})",
        beside_t2.right(),
        archive_t2.left()
    );
    assert!(
        archive_t2.right() <= row_t2_hover.right(),
        "t2 archive button ({:?}) must remain inside row ({:?})",
        archive_t2.right(),
        row_t2_hover.right()
    );
    assert!(
        title_t2_hover.size.width < title_t2_rest.size.width,
        "t2 title must shrink in-flow on hover ({:?} vs rest {:?})",
        title_t2_hover.size.width,
        title_t2_rest.size.width
    );
    assert!(
        (f32::from(row_t2_hover.size.height) - f32::from(row_t2_rest.size.height)).abs() < 0.5,
        "hovering t2 must not change row height ({:?} vs rest {:?})",
        row_t2_hover.size.height,
        row_t2_rest.size.height
    );

    // Clicking beside button opens `t2` beside without switching focused topic `t1`.
    vcx.simulate_click(beside_t2.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("t1"));
    assert_eq!(
        shell
            .read_with(vcx, |s, _| s.board.beside_topic.clone())
            .as_deref(),
        Some("t2")
    );

    // Unhovered `t2` while open beside: quiet split badge keeps height invariant and shrinks title vs plain rest.
    crate::kit::motion::set_hover("bot-topic-t2", false, true);
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("bot-topic-archive-t2").is_none());
    let row_t2_beside_rest = vcx
        .debug_bounds("bot-topic-t2")
        .expect("t2 beside rest row");
    let title_t2_beside_rest = vcx
        .debug_bounds("bot-topic-title-t2")
        .expect("t2 beside rest title");
    assert!(
        title_t2_beside_rest.size.width < title_t2_rest.size.width,
        "beside badge should reserve space at rest ({:?} vs {:?})",
        title_t2_beside_rest.size.width,
        title_t2_rest.size.width
    );
    assert!(
        (f32::from(row_t2_beside_rest.size.height) - f32::from(row_t2_rest.size.height)).abs()
            < 0.5
    );

    // Re-hover `t2` (now open beside) and click Archive button -> dispatches ArchiveWorkspaceTopic without focusing `t2`.
    crate::kit::motion::set_hover("bot-topic-t2", true, true);
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let title_t2_beside_hover = vcx
        .debug_bounds("bot-topic-title-t2")
        .expect("t2 beside title hovered");
    let beside_t2_again = vcx
        .debug_bounds("bot-topic-beside-t2")
        .expect("t2 beside button again");
    let archive_t2_again = vcx
        .debug_bounds("bot-topic-archive-t2")
        .expect("t2 archive button again");
    assert!(f32::from(title_t2_beside_hover.right()) + 5.0 <= f32::from(beside_t2_again.left()));
    shell.update(vcx, |shell, _| {
        shell.board_calls_for_test();
    });
    vcx.simulate_click(archive_t2_again.center(), Default::default());
    vcx.run_until_parked();
    let calls = shell.update(vcx, |shell, _| shell.board_calls_for_test());
    assert!(
        calls.iter().any(|(method, params)| {
            method == methods::ARCHIVE_WORKSPACE_TOPIC && params["chatId"] == "t2"
        }),
        "clicking archive button must call ArchiveWorkspaceTopic for t2: {calls:?}"
    );
    assert_eq!(board_chat(&shell, vcx).as_deref(), Some("t1"));
    crate::kit::motion::set_hover("bot-topic-t2", false, true);

    // 2. Hover focused topic `t1` (Archive button only).
    crate::kit::motion::set_hover("bot-topic-t1", true, true);
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let row_t1_hover = vcx.debug_bounds("bot-topic-t1").expect("t1 row hovered");
    let title_t1_hover = vcx
        .debug_bounds("bot-topic-title-t1")
        .expect("t1 title hovered");
    assert!(vcx.debug_bounds("bot-topic-beside-t1").is_none());
    let archive_t1 = vcx
        .debug_bounds("bot-topic-archive-t1")
        .expect("t1 archive button");
    assert!(
        f32::from(title_t1_hover.right()) + 5.0 <= f32::from(archive_t1.left()),
        "t1 title right ({:?}) must sit strictly left of archive button ({:?})",
        title_t1_hover.right(),
        archive_t1.left()
    );
    assert!(archive_t1.right() <= row_t1_hover.right());
    assert!(title_t1_hover.size.width < title_t1_rest.size.width);
    assert!((f32::from(row_t1_hover.size.height) - f32::from(row_t1_rest.size.height)).abs() < 0.5);
    crate::kit::motion::set_hover("bot-topic-t1", false, true);

    // 3. Hover topic `t3` with a worktree sub-line: buttons stay on the title line and never overlap title or worktree.
    crate::kit::motion::set_hover("bot-topic-t3", true, true);
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let row_t3_hover = vcx.debug_bounds("bot-topic-t3").expect("t3 row hovered");
    let title_t3_hover = vcx
        .debug_bounds("bot-topic-title-t3")
        .expect("t3 title hovered");
    let worktree_t3 = vcx
        .debug_bounds("bot-topic-worktree-t3")
        .expect("t3 worktree line");
    let beside_t3 = vcx
        .debug_bounds("bot-topic-beside-t3")
        .expect("t3 beside button");
    let archive_t3 = vcx
        .debug_bounds("bot-topic-archive-t3")
        .expect("t3 archive button");

    assert!(f32::from(title_t3_hover.right()) + 5.0 <= f32::from(beside_t3.left()));
    assert!(beside_t3.right() < archive_t3.left());
    assert!(title_t3_hover.size.width < title_t3_rest.size.width);
    assert!(
        f32::from(beside_t3.bottom()) <= f32::from(worktree_t3.top()) + 0.5,
        "beside button ({:?}) must stay above worktree sub-line ({:?})",
        beside_t3.bottom(),
        worktree_t3.top()
    );
    assert!(
        f32::from(archive_t3.bottom()) <= f32::from(worktree_t3.top()) + 0.5,
        "archive button ({:?}) must stay above worktree sub-line ({:?})",
        archive_t3.bottom(),
        worktree_t3.top()
    );
    assert!(
        (f32::from(row_t3_hover.size.height) - f32::from(row_t3_rest.size.height)).abs() < 0.5,
        "hovering worktree topic t3 must not change row height ({:?} vs rest {:?})",
        row_t3_hover.size.height,
        row_t3_rest.size.height
    );
    crate::kit::motion::set_hover("bot-topic-t3", false, true);
}

/// Work v2 Step 3: inline `delegate_work` cards render with live phase,
/// Work detail jump, and direct worker session jump (no approval chrome),
/// while `propose_plan` cards retain `Work · Awaiting approval` chrome.
#[gpui::test]
fn work_v2_inline_delegate_and_plan_cards_render_and_navigate(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    use cypher_doc::{MessagePart, MessageRole, SessionMessageEntry};
    use cypher_proto::{StepState, ToolCall, WorkKind, WorkState, WorkStep};

    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    let slot_state = shell.read_with(vcx, |shell, _| {
        shell.tiles.slots[&shell.board.slot.unwrap()].state.clone()
    });

    let mut del = parallel_work(
        "w-del",
        "bob-chat",
        "Add webhook retry backoff",
        WorkState::Running,
        None,
        None,
    );
    del.kind = WorkKind::Delegate;
    del.tool_call_id = Some("call-del".into());
    del.summary = Some("Add exponential backoff with jitter.".into());
    del.decision = Some(cypher_proto::PlanDecision {
        approve: true,
        at: 100,
    });
    del.steps = vec![WorkStep {
        id: "s1".into(),
        title: "Add webhook retry backoff".into(),
        project: Some("sp-1".into()),
        detail: None,
        state: StepState::Running,
        sessions: vec!["sess-w1".into()],
        note: None,
        started_at: Some(100),
        ended_at: None,
        session_choice: Default::default(),
    }];

    let mut plan = parallel_work(
        "w-plan",
        "bob-chat",
        "Refactor checkout service",
        WorkState::Proposed,
        None,
        None,
    );
    plan.kind = WorkKind::Orchestrate;
    plan.tool_call_id = Some("call-plan".into());
    plan.steps = vec![
        WorkStep {
            id: "p1".into(),
            title: "Extract pricing".into(),
            project: Some("sp-1".into()),
            detail: None,
            state: StepState::Pending,
            sessions: vec![],
            note: None,
            started_at: None,
            ended_at: None,
            session_choice: Default::default(),
        },
        WorkStep {
            id: "p2".into(),
            title: "Update tests".into(),
            project: Some("sp-1".into()),
            detail: None,
            state: StepState::Pending,
            sessions: vec![],
            note: None,
            started_at: None,
            ended_at: None,
            session_choice: Default::default(),
        },
    ];

    let mut worker_chat = test_chat("sess-w1", false);
    worker_chat.title = Some("Webhook retry worker".into());
    worker_chat.branch = Some("cypher/webhook-retry".into());
    worker_chat.started_by = Some(cypher_proto::ChatStartedBy {
        bot_id: "bob".into(),
        work_id: Some("w-del".into()),
    });

    state.update(vcx, |s, cx| {
        s.apply_spaces(vec![cypher_proto::Space {
            id: "sp-1".into(),
            name: Some("web-api".into()),
            ..crate::test_fixtures::space()
        }]);
        s.apply_chats(vec![
            test_chat("a", false),
            test_bot_chat("bob"),
            worker_chat,
            test_chat("coord-1", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            work: vec![del, plan],
            ..Default::default()
        });
        cx.notify();
    });

    let tool_part = |id: &str, name: &str, title: &str, resolved: bool, output: Option<&str>| {
        MessagePart::Tool {
            id: id.into(),
            call: ToolCall::Unknown {
                name: name.into(),
                input: Some(serde_json::json!({ "title": title, "project": "web-api" })),
            },
            is_error: false,
            resolved,
            output: output.map(String::from),
            progress: None,
            diff: None,
            output_ref: None,
            output_bytes: None,
            diff_ref: None,
            diff_stats: None,
            permission: None,
        }
    };
    slot_state.update(vcx, |s, cx| {
        s.apply_transcript(vec![SessionMessageEntry {
            id: "m-work-v2".into(),
            role: MessageRole::Assistant,
            parts: vec![
                tool_part(
                    "call-stream",
                    "delegate_work",
                    "Streaming check",
                    false,
                    None,
                ),
                tool_part(
                    "call-del",
                    "delegate_work",
                    "Add webhook retry backoff",
                    true,
                    Some("Delegated work \"Add webhook retry backoff\" (work w-del) in web-api is starting now."),
                ),
                tool_part(
                    "call-plan",
                    "propose_plan",
                    "Refactor checkout service",
                    true,
                    Some("The plan \"Refactor checkout service\" (work w-plan) is waiting for your owner's approval."),
                ),
            ],
            ..crate::test_fixtures::entry()
        }]);
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(
        vcx.debug_bounds("bot-delegate-pending-call-stream")
            .is_some(),
        "streaming delegate_work call renders pending inline card before BotWork lands"
    );
    assert!(
        vcx.debug_bounds("bot-delegate-card-w-del").is_some(),
        "matched delegate_work renders inline Work card"
    );
    assert!(
        vcx.debug_bounds("bot-plan-awaiting-w-del").is_none(),
        "auto-dispatched Delegate card must never show awaiting-approval chrome"
    );
    assert!(
        vcx.debug_bounds("bot-plan-card-w-plan").is_some(),
        "propose_plan renders Plan card"
    );
    assert!(
        vcx.debug_bounds("bot-plan-awaiting-w-plan").is_some(),
        "awaiting propose_plan shows Work · Awaiting approval status"
    );

    let details = vcx
        .debug_bounds("bot-delegate-details-w-del")
        .expect("Details link on inline Delegate card");
    vcx.simulate_click(details.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.panel, Some(PanelItem::WorkItem("w-del".into())));
    });

    let sess = vcx
        .debug_bounds("bot-delegate-session-w-del")
        .expect("Session jump button on inline Delegate card");
    vcx.simulate_click(sess.center(), Default::default());
    vcx.run_until_parked();
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.panel, Some(PanelItem::Session("sess-w1".into())));
    });
}

/// Work v2 Step 3: Work Detail renders single-task Delegate layout (no step
/// rail / coordinator link), multi-step Orchestrate layout (with rail +
/// Coordinator link), and gates + dispatches the bottom Live Steer bar via
/// `SteerBotWork` RPC without mutating `BotWork`.
#[gpui::test]
fn work_v2_detail_layouts_and_live_steer_rpc(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    use cypher_proto::{StepState, WorkKind, WorkState, WorkStep};

    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    let mut del = parallel_work(
        "w-del",
        "bob-chat",
        "Add webhook retry backoff",
        WorkState::Running,
        None,
        None,
    );
    del.kind = WorkKind::Delegate;
    del.summary = Some("Add capped backoff and unit tests.".into());
    del.instruction = "Update dispatch.ts and verify webhook retry tests.".into();
    del.started_at = Some(100);
    del.worktree = Some(true);
    del.steps = vec![WorkStep {
        id: "s1".into(),
        title: "Add webhook retry backoff".into(),
        project: Some("sp-1".into()),
        detail: None,
        state: StepState::Running,
        sessions: vec!["sess-w1".into()],
        note: Some("Running unit suite".into()),
        started_at: Some(100),
        ended_at: None,
        session_choice: Default::default(),
    }];

    let mut del_done = del.clone();
    del_done.id = "w-del-done".into();
    del_done.state = WorkState::Done;
    del_done.ended_at = Some(61_000);
    del_done.result = Some("All 18 webhook tests pass.".into());

    let mut del_stopping = del.clone();
    del_stopping.id = "w-del-stop".into();
    del_stopping.stop_requested_at = Some(200);

    let mut orch = parallel_work(
        "w-orch",
        "bob-chat",
        "Migrate auth tokens",
        WorkState::Running,
        None,
        None,
    );
    orch.kind = WorkKind::Orchestrate;
    orch.thread_chat_id = Some("coord-1".into());
    orch.steps = vec![
        WorkStep {
            id: "o1".into(),
            title: "Inventory".into(),
            project: Some("sp-1".into()),
            detail: None,
            state: StepState::Done,
            sessions: vec![],
            note: None,
            started_at: Some(100),
            ended_at: Some(200),
            session_choice: Default::default(),
        },
        WorkStep {
            id: "o2".into(),
            title: "Add exchange endpoint".into(),
            project: Some("sp-1".into()),
            detail: None,
            state: StepState::Running,
            sessions: vec![],
            note: None,
            started_at: Some(200),
            ended_at: None,
            session_choice: Default::default(),
        },
    ];

    let mut worker_chat = test_chat("sess-w1", false);
    worker_chat.title = Some("Webhook retry worker".into());
    worker_chat.branch = Some("cypher/webhook-retry".into());
    worker_chat.started_by = Some(cypher_proto::ChatStartedBy {
        bot_id: "bob".into(),
        work_id: Some("w-del".into()),
    });

    state.update(vcx, |s, cx| {
        s.apply_spaces(vec![cypher_proto::Space {
            id: "sp-1".into(),
            name: Some("web-api".into()),
            ..crate::test_fixtures::space()
        }]);
        s.apply_chats(vec![
            test_chat("a", false),
            test_bot_chat("bob"),
            worker_chat,
            test_chat("coord-1", false),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            work: vec![del.clone(), del_done, del_stopping, orch],
            ..Default::default()
        });
        cx.notify();
    });

    // 1. Running Delegate: single-task layout + live steer bar, no step rail / coordinator link.
    shell.update(vcx, |shell, cx| {
        shell.open_panel(PanelItem::WorkItem("w-del".into()), cx);
        shell.settle_panel_for_test();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bot-work-delegate-body").is_some());
    assert!(vcx.debug_bounds("bot-work-delegate-session").is_some());
    assert!(vcx.debug_bounds("bot-work-delegate-diff").is_some());
    assert!(vcx.debug_bounds("bot-work-delegate-time").is_some());
    assert!(vcx.debug_bounds("bot-work-level").is_some());
    assert!(vcx.debug_bounds("bot-work-steer-bar").is_some());
    assert!(vcx.debug_bounds("bot-work-orchestrate-flow").is_none());
    assert!(vcx.debug_bounds("bot-work-thread").is_none());
    assert!(vcx.debug_bounds("bot-plan-approve").is_none());

    // 2. Typing and pressing Enter submits SteerBotWork RPC with fresh UUID messageId,
    //    clears input, shows "Steer sent", and NEVER writes steer prose onto BotWork.
    let steer_input = shell
        .read_with(vcx, |s, _| s.work_steer_input_for_test())
        .expect("steer input entity");
    shell.update(vcx, |s, _| {
        s.board_calls_for_test();
        s.board.call_replies.push_back(Ok(serde_json::json!({
            "workId": "w-del",
            "chatId": "sess-w1",
            "messageId": "ack",
            "queued": true
        })));
    });
    steer_input.update(vcx, |field, cx| {
        field.set_text("Cap retries at 3 attempts", cx);
    });
    vcx.update(|window, cx| {
        steer_input.focus_handle(cx).focus(window, cx);
        window.refresh();
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let calls = shell.update(vcx, |s, _| s.board_calls_for_test());
    let steer_call = calls
        .iter()
        .find(|(m, _)| m == methods::STEER_BOT_WORK)
        .expect("SteerBotWork RPC emitted on Enter");
    assert_eq!(steer_call.1["workId"], "w-del");
    assert_eq!(steer_call.1["prompt"], "Cap retries at 3 attempts");
    let msg_id = steer_call.1["messageId"]
        .as_str()
        .expect("messageId string");
    assert!(
        uuid::Uuid::parse_str(msg_id).is_ok(),
        "fresh UUID messageId"
    );
    assert_eq!(steer_input.read_with(vcx, |f, _| f.text().to_string()), "");
    assert!(
        vcx.debug_bounds("bot-work-steer-sent").is_some(),
        "quiet confirmation after successful steer"
    );
    assert_eq!(
        shell.read_with(vcx, |s, _| s.work_steer_state_for_test()),
        Some(("w-del".into(), false, None, Some("Steer sent".into())))
    );
    // Verify BotWork row was untouched.
    state.read_with(vcx, |s, _| {
        let row = s.bot_records.work.iter().find(|w| w.id == "w-del").unwrap();
        assert_eq!(row.instruction, del.instruction);
        assert_eq!(row.summary, del.summary);
        assert!(row.steered.is_empty());
    });

    // 3. Error reply preserves typed prompt and displays inline error.
    shell.update(vcx, |s, _| {
        s.board
            .call_replies
            .push_back(Err("worker host offline".into()));
    });
    steer_input.update(vcx, |field, cx| {
        field.set_text("Also test jitter seed", cx);
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let send_btn = vcx
        .debug_bounds("bot-work-steer-send")
        .expect("steer send button");
    vcx.simulate_click(send_btn.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert_eq!(
        steer_input.read_with(vcx, |f, _| f.text().to_string()),
        "Also test jitter seed",
        "failed steer preserves prompt for retry"
    );
    assert!(vcx.debug_bounds("bot-work-steer-error").is_some());
    assert_eq!(
        shell.read_with(vcx, |s, _| s.work_steer_state_for_test()),
        Some((
            "w-del".into(),
            false,
            Some("worker host offline".into()),
            None
        ))
    );

    // 4. Stopping and Done work hide the steer bar.
    for hidden_id in ["w-del-stop", "w-del-done"] {
        shell.update(vcx, |shell, cx| {
            shell.open_panel(PanelItem::WorkItem(hidden_id.into()), cx);
            shell.settle_panel_for_test();
        });
        vcx.run_until_parked();
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("bot-work-steer-bar").is_none(),
            "{hidden_id} must hide steer bar"
        );
    }

    // 5. Running Orchestrate preserves multi-step rail, Coordinator thread link, and steer bar.
    shell.update(vcx, |shell, cx| {
        shell.open_panel(PanelItem::WorkItem("w-orch".into()), cx);
        shell.settle_panel_for_test();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("bot-work-orchestrate-flow").is_some());
    assert!(vcx.debug_bounds("bot-work-thread").is_some());
    assert!(vcx.debug_bounds("bot-work-steer-bar").is_some());
    assert!(vcx.debug_bounds("bot-work-delegate-body").is_none());
}

/// Work v2 Step 3: History panel defaults to Topic-grouped `Topics` tab with
/// spawned Work nested under each Topic (open and archived), and switches to
/// `All Work` with parent Topic context and direct click into Work detail.
#[gpui::test]
fn work_v2_history_topic_grouped_and_all_work_tabs(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    use cypher_proto::{WorkKind, WorkState};

    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());

    let mut w_del = parallel_work(
        "w-del",
        "t-open",
        "Add webhook retry backoff",
        WorkState::Done,
        Some(5_000),
        Some(5_000),
    );
    w_del.kind = WorkKind::Delegate;

    let mut w_orch = parallel_work(
        "w-orch",
        "t-arch",
        "Fix invoice rounding",
        WorkState::Done,
        Some(4_000),
        Some(4_000),
    );
    w_orch.kind = WorkKind::Orchestrate;

    state.update(vcx, |s, cx| {
        let mut bob = test_bot("bob");
        bob.chat_id = "t-open".into();
        s.apply_bots(vec![bob]);
        s.apply_chats(vec![
            test_chat("a", false),
            topic_chat("t-open", false),
            topic_chat("t-arch", true),
        ]);
        s.apply_bot_records(cypher_proto::BotRecords {
            segments: vec![
                parallel_segment("t-arch", 1, "closed", "Billing fixes", None),
                parallel_segment("t-open", 2, "open", "Webhook reliability", None),
            ],
            work: vec![w_del, w_orch],
            ..Default::default()
        });
        cx.notify();
    });

    shell.update(vcx, |shell, cx| {
        shell.open_history(cx);
        shell.settle_panel_for_test();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("history-topics-list").is_some());
    assert!(vcx.debug_bounds("history-topic-t-open").is_some());
    assert!(vcx.debug_bounds("history-topic-work-w-del").is_some());
    assert!(vcx.debug_bounds("history-topic-t-arch").is_some());
    assert!(vcx.debug_bounds("history-topic-work-w-orch").is_some());

    // Switch to All Work tab (`history-tab-1`) and click into Work detail.
    let all_work_tab = vcx
        .debug_bounds("history-tab-1")
        .expect("All Work tab button");
    vcx.simulate_click(all_work_tab.center(), Default::default());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("history-all-work-list").is_some());
    let row = vcx
        .debug_bounds("history-work-w-del")
        .expect("Delegate work row in All Work tab");
    vcx.simulate_click(row.center(), Default::default());
    vcx.run_until_parked();

    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.panel, Some(PanelItem::WorkItem("w-del".into())));
    });
}

#[gpui::test]
fn desktop_control_status_bar_shows_holder_stops_lock_and_hides_on_computer_use_settings(
    cx: &mut gpui::TestAppContext,
) {
    cx.background_executor.allow_parking();
    use async_trait::async_trait;
    use cypher_proto::{
        ComputerUseLockHolder, ComputerUsePermissionState, ComputerUseSettings, ComputerUseStatus,
        StopDesktopControlReply,
    };
    use cypher_rpc::{RpcError, RpcReply, RpcService, methods};
    use std::sync::{Arc, Mutex};

    struct DesktopLockStub {
        active_lock: Mutex<Option<ComputerUseLockHolder>>,
        stop_calls: Mutex<usize>,
    }

    impl DesktopLockStub {
        fn status(&self) -> ComputerUseStatus {
            ComputerUseStatus {
                platform_supported: true,
                desktop_host_active: true,
                enabled: true,
                eligible: true,
                screen_recording: ComputerUsePermissionState::Granted,
                accessibility: ComputerUsePermissionState::Granted,
                ready: true,
                reason: None,
                active_lock: self.active_lock.lock().unwrap().clone(),
                default_model: None,
                background_only: None,
                show_cursor: None,
            }
        }
    }

    #[async_trait]
    impl RpcService for DesktopLockStub {
        async fn handle(
            &self,
            method: &str,
            _params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            match method {
                methods::GET_COMPUTER_USE_STATUS => RpcReply::value(&self.status()),
                methods::GET_COMPUTER_USE_SETTINGS => RpcReply::value(&ComputerUseSettings {
                    enabled: true,
                    ..Default::default()
                }),
                methods::STOP_DESKTOP_CONTROL => {
                    *self.stop_calls.lock().unwrap() += 1;
                    let released = self.active_lock.lock().unwrap().take().map(|h| h.chat_id);
                    RpcReply::value(&StopDesktopControlReply {
                        stopped: released.is_some(),
                        released_chat_id: released,
                    })
                }
                other => Err(RpcError::UnknownMethod(other.into())),
            }
        }
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let stub = Arc::new(DesktopLockStub {
        active_lock: Mutex::new(Some(ComputerUseLockHolder {
            chat_id: "c1".into(),
            session_label: Some("Safari automation".into()),
            acquired_at_ms: 100,
            last_activity_at_ms: 200,
        })),
        stop_calls: Mutex::new(0),
    });
    let engine = {
        let _guard = rt.enter();
        crate::state::EngineHandle::for_service(stub.clone())
    };

    let (shell, vcx, _) = workspace_board(cx);
    let state = shell.read_with(vcx, |shell, _| shell.state.clone());
    state.update(vcx, |s, cx| {
        s.set_engine_for_test(engine);
        s.apply_computer_use(stub.status());
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear();
    });
    vcx.run_until_parked();

    // Visible in desktop chrome while lock is held outside Computer Use settings.
    assert!(
        vcx.debug_bounds("desktop-control-status-bar").is_some(),
        "desktop control status chrome must be visible while desktop lock is held"
    );
    assert!(vcx.debug_bounds("desktop-control-status-stop").is_some());

    // Hidden on Settings → Computer Use so the active lock isn't shown twice.
    shell.update(vcx, |shell, cx| {
        shell.open_settings(SettingsSection::ComputerUse, cx);
    });
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear();
    });
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("desktop-control-status-bar").is_none(),
        "desktop control status bar must not duplicate the lock card on Computer Use settings"
    );

    // Return to main workspace view and click Stop in the status bar.
    shell.update(vcx, |shell, cx| {
        shell.navigate_back(cx);
    });
    vcx.run_until_parked();
    vcx.update(|w, cx| {
        w.refresh();
        w.draw(cx).clear();
    });
    vcx.run_until_parked();
    let stop_btn = vcx
        .debug_bounds("desktop-control-status-stop")
        .expect("Stop button in desktop control status bar");
    vcx.simulate_click(stop_btn.center(), Default::default());

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        vcx.run_until_parked();
        vcx.update(|w, cx| {
            w.refresh();
            w.draw(cx).clear();
        });
        vcx.run_until_parked();
        if state.read_with(vcx, |s, _| {
            s.computer_use
                .as_ref()
                .is_some_and(|st| st.active_lock.is_none())
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "StopDesktopControl from shell bar timed out"
        );
        std::thread::yield_now();
    }

    assert_eq!(*stub.stop_calls.lock().unwrap(), 1);
    assert!(
        vcx.debug_bounds("desktop-control-status-bar").is_none(),
        "status bar must disappear once desktop control lock is released"
    );
}

/// Active horizontal width tweens (`panel_tween`, `dock.tween`, `sidebar_tween`)
/// freeze the transcript's horizontal layout width and defer `set_viewport_size`
/// width updates across all mid-flight frames, while allowing vertical
/// `terminal_tween` height updates immediately, then snap cleanly in ONE pass
/// once the tween settles.
#[gpui::test]
fn horizontal_tweens_hold_transcript_width_until_settle_and_reflow_once(
    cx: &mut gpui::TestAppContext,
) {
    use bots::PanelItem;
    use session::HorizontalWidthHold;
    use std::time::{Duration, Instant};

    let (shell, vcx, sid) = workspace_board(cx);
    vcx.update(|window, cx| {
        cx.set_reduce_motion(false);
        window.refresh();
    });
    vcx.run_until_parked();

    let transcript = shell.read_with(vcx, |s, _| s.tiles.slots[&sid].transcript.clone());
    let resting_w = transcript
        .read_with(vcx, |t, _| t.viewport_size())
        .expect("initial viewport size")
        .0;
    assert!(resting_w > 300.0);

    // 1. Botboard Right Detail Panel (`panel_tween`) open:
    //    Multiple mid-flight frames must trigger ZERO transcript width updates
    //    even while `slot.area` shrinks frame-by-frame.
    let updates_before = transcript.read_with(vcx, |t, _| t.viewport_width_updates());
    let t0 = Instant::now();
    shell.update(vcx, |s, cx| {
        s.open_panel(PanelItem::NeedsYou, cx);
        if let Some(t) = s.board.panel_tween.as_mut() {
            t.started = t0;
        }
    });
    for ms in [30_u64, 90, 150] {
        shell.update(vcx, |s, cx| {
            s.motion.clock_override = Some(t0 + Duration::from_millis(ms));
            cx.notify();
        });
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        assert_eq!(
            transcript.read_with(vcx, |t, _| t.viewport_width_updates()),
            updates_before,
            "mid-flight panel_tween at {ms}ms must not reflow transcript width"
        );
        assert!(
            (transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0) - resting_w).abs()
                <= 0.5,
            "transcript width must remain held at {resting_w} during panel_tween"
        );
        shell.read_with(vcx, |s, _| {
            assert!(s.is_horizontal_tween_active(sid));
            assert!(matches!(
                s.tiles.slots[&sid].horizontal_hold,
                HorizontalWidthHold::Holding { outer: true, .. }
            ));
        });
    }

    // Simultaneous vertical height change (`terminal_tween`) still updates
    // height immediately while horizontal width stays held.
    let height_before = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().1);
    shell.update(vcx, |s, cx| {
        let slot = s.tiles.slots.get_mut(&sid).unwrap();
        slot.terminal_open = true;
        slot.terminal_tween = Some(WidthTween {
            from: 0.0,
            to: 180.0,
            started: t0 + Duration::from_millis(50),
        });
        s.motion.clock_override = Some(t0 + Duration::from_millis(150));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let (w_mid, h_mid) = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap());
    assert!((w_mid - resting_w).abs() <= 0.5);
    assert!(
        h_mid < height_before - 10.0,
        "vertical terminal_tween height must still update during horizontal hold"
    );
    assert_eq!(
        transcript.read_with(vcx, |t, _| t.viewport_width_updates()),
        updates_before
    );
    // Close terminal again cleanly before settling panel_tween.
    shell.update(vcx, |s, cx| {
        let slot = s.tiles.slots.get_mut(&sid).unwrap();
        slot.terminal_open = false;
        slot.terminal_tween = None;
        cx.notify();
    });

    // Settle `panel_tween`: frame 1 paints final `slot.area` (`AwaitAreaPaint`),
    // frame 2 releases to `Idle` with EXACTLY ONE width update to the final width.
    shell.update(vcx, |s, cx| {
        s.motion.clock_override = Some(t0 + Duration::from_secs(1));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let narrowed_w = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0);
    assert!(
        narrowed_w < resting_w - 50.0,
        "settled panel should narrow transcript ({narrowed_w} vs {resting_w})"
    );
    assert_eq!(
        transcript.read_with(vcx, |t, _| t.viewport_width_updates()),
        updates_before + 1,
        "panel_tween settle must trigger exactly one transcript width update"
    );
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.tiles.slots[&sid].horizontal_hold,
            HorizontalWidthHold::Idle
        );
    });

    // 2. Left Sidebar (`sidebar_tween`) collapse:
    let updates_before = transcript.read_with(vcx, |t, _| t.viewport_width_updates());
    let t1 = t0 + Duration::from_secs(2);
    shell.update(vcx, |s, cx| {
        s.toggle_sidebar(cx);
        if let Some(t) = s.motion.sidebar_tween.as_mut() {
            t.started = t1;
        }
    });
    for ms in [40_u64, 120] {
        shell.update(vcx, |s, cx| {
            s.motion.clock_override = Some(t1 + Duration::from_millis(ms));
            cx.notify();
        });
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        assert_eq!(
            transcript.read_with(vcx, |t, _| t.viewport_width_updates()),
            updates_before,
            "mid-flight sidebar_tween at {ms}ms must not reflow transcript width"
        );
    }
    shell.update(vcx, |s, cx| {
        s.motion.clock_override = Some(t1 + Duration::from_secs(1));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let expanded_w = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0);
    assert!(expanded_w > narrowed_w + 50.0);
    assert_eq!(
        transcript.read_with(vcx, |t, _| t.viewport_width_updates()),
        updates_before + 1,
        "sidebar_tween settle must trigger exactly one transcript width update"
    );

    // 3. Session Right Dock (`dock.tween`): close panel immediately first so the
    //    dock is free to open beside the chat.
    shell.update(vcx, |s, cx| {
        s.close_panel_now(cx);
        s.clear_all_horizontal_holds();
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let pre_dock_w = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0);
    let updates_before = transcript.read_with(vcx, |t, _| t.viewport_width_updates());
    let t2 = t1 + Duration::from_secs(2);
    shell.update(vcx, |s, cx| {
        s.toggle_dock(sid, cx);
        if let Some(t) = s.tiles.slots.get_mut(&sid).unwrap().dock.tween.as_mut() {
            t.started = t2;
        }
    });
    for ms in [30_u64, 110] {
        shell.update(vcx, |s, cx| {
            s.motion.clock_override = Some(t2 + Duration::from_millis(ms));
            cx.notify();
        });
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
        assert_eq!(
            transcript.read_with(vcx, |t, _| t.viewport_width_updates()),
            updates_before,
            "mid-flight dock.tween at {ms}ms must not reflow transcript width"
        );
        assert!(
            (transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0) - pre_dock_w).abs()
                <= 0.5
        );
    }
    shell.update(vcx, |s, cx| {
        s.motion.clock_override = Some(t2 + Duration::from_secs(1));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let post_dock_w = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0);
    assert!(post_dock_w < pre_dock_w - 50.0);
    assert_eq!(
        transcript.read_with(vcx, |t, _| t.viewport_width_updates()),
        updates_before + 1,
        "dock.tween settle must trigger exactly one transcript width update"
    );
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.tiles.slots[&sid].horizontal_hold,
            HorizontalWidthHold::Idle
        );
    });
}

/// Reversing a panel tween mid-flight keeps holding the original pre-tween
/// resting width until the reversed tween completes, then settles back to
/// `Idle` with zero intermediate reflows and zero stuck hold.
#[gpui::test]
fn mid_flight_horizontal_tween_reversal_settles_cleanly_without_reflow(
    cx: &mut gpui::TestAppContext,
) {
    use bots::PanelItem;
    use session::HorizontalWidthHold;
    use std::time::{Duration, Instant};

    let (shell, vcx, sid) = workspace_board(cx);
    vcx.update(|window, cx| {
        cx.set_reduce_motion(false);
        window.refresh();
    });
    vcx.run_until_parked();

    let transcript = shell.read_with(vcx, |s, _| s.tiles.slots[&sid].transcript.clone());
    let resting_w = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0);
    let updates_before = transcript.read_with(vcx, |t, _| t.viewport_width_updates());

    // Begin opening panel and advance mid-flight.
    let t0 = Instant::now();
    shell.update(vcx, |s, cx| {
        s.open_panel(PanelItem::NeedsYou, cx);
        if let Some(t) = s.board.panel_tween.as_mut() {
            t.started = t0;
        }
        s.motion.clock_override = Some(t0 + Duration::from_millis(90));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert_eq!(
        transcript.read_with(vcx, |t, _| t.viewport_width_updates()),
        updates_before
    );

    // Reverse mid-flight: close panel before open completes.
    let t1 = t0 + Duration::from_millis(90);
    shell.update(vcx, |s, cx| {
        s.close_panel(cx);
        if let Some(t) = s.board.panel_tween.as_mut() {
            t.started = t1;
        }
        s.motion.clock_override = Some(t1 + Duration::from_millis(80));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert_eq!(
        transcript.read_with(vcx, |t, _| t.viewport_width_updates()),
        updates_before
    );

    // Settle reversed close tween: returns to original width with ZERO reflows.
    shell.update(vcx, |s, cx| {
        s.motion.clock_override = Some(t1 + Duration::from_secs(1));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert_eq!(
        transcript.read_with(vcx, |t, _| t.viewport_width_updates()),
        updates_before,
        "mid-flight open->close reversal back to the same resting width must cause zero reflows"
    );
    assert!(
        (transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0) - resting_w).abs() <= 0.5
    );
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.tiles.slots[&sid].horizontal_hold,
            HorizontalWidthHold::Idle
        );
    });
}

/// Reduced motion and live manual drag-resize bypass the horizontal tween hold
/// and update transcript width immediately.
#[gpui::test]
fn reduced_motion_and_manual_drag_resize_update_width_immediately(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    use session::HorizontalWidthHold;

    let (shell, vcx, sid) = workspace_board(cx);
    let transcript = shell.read_with(vcx, |s, _| s.tiles.slots[&sid].transcript.clone());

    // 1. Reduced motion: snap immediately with zero hold.
    vcx.update(|window, cx| {
        cx.set_reduce_motion(true);
        window.refresh();
    });
    vcx.run_until_parked();
    let resting_w = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0);
    shell.update(vcx, |s, cx| s.open_panel(PanelItem::NeedsYou, cx));
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    shell.read_with(vcx, |s, _| {
        assert!(!s.is_horizontal_tween_active(sid));
        assert_eq!(
            s.tiles.slots[&sid].horizontal_hold,
            HorizontalWidthHold::Idle
        );
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let after_w = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0);
    assert!(
        after_w < resting_w - 50.0,
        "reduced motion must update width immediately"
    );
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.tiles.slots[&sid].horizontal_hold,
            HorizontalWidthHold::Idle
        );
    });

    // 2. Manual drag-resize (no active tween) with animations enabled updates immediately.
    vcx.update(|window, cx| {
        cx.set_reduce_motion(false);
        window.refresh();
    });
    vcx.run_until_parked();
    let before_drag_w = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0);
    shell.update(vcx, |s, cx| {
        s.settings.bot_panel_width = (s.settings.bot_panel_width + 80.0)
            .clamp(crate::prefs::BOT_PANEL_MIN, crate::prefs::BOT_PANEL_MAX);
        s.board.panel_tween = None;
        s.clear_horizontal_hold_for_slot(sid);
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    let after_drag_w = transcript.read_with(vcx, |t, _| t.viewport_size().unwrap().0);
    assert!(
        after_drag_w < before_drag_w - 40.0,
        "manual panel drag-resize must narrow transcript immediately without hold"
    );
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.tiles.slots[&sid].horizontal_hold,
            HorizontalWidthHold::Idle
        );
    });
}

/// Sliding a heavy markdown `WorkItem` panel across `panel_tween` frames must
/// not re-parse its markdown (`panel_markdown`) or re-shape its `JustifiedText`
/// paragraphs on intermediate animation frames.
#[gpui::test]
fn right_panel_slide_caches_markdown_parses_and_justified_text_shaping(
    cx: &mut gpui::TestAppContext,
) {
    use bots::PanelItem;
    use cypher_proto::{WorkKind, WorkState};
    use std::time::{Duration, Instant};

    let (shell, vcx, sid) = workspace_board(cx);
    let state = shell.read_with(vcx, |s, _| s.state.clone());

    let unique_tag = "rp-cache-unique-body-9f1a";
    let mut work = parallel_work(
        "w-md-cache",
        "c-bob",
        "Long markdown panel cache check",
        WorkState::Done,
        Some(5_000),
        Some(10_000),
    );
    work.kind = WorkKind::Orchestrate;
    work.instruction = format!(
        "Audit the invoice rounding across all currency paths ({unique_tag}).\n\n\
         Ensure every subtotal matches the ledger totals without drift across multi-line invoices."
    );
    work.result = Some(format!(
        "## Summary ({unique_tag})\n\n\
         Verified 38 rounding paths across the billing client and ledger API. Every total now \
         matches to the cent under half-up rounding with zero regressions in the invoice PDF layout.\n\n\
         - Normalized per-line rounding in `src/billing/rounding.rs` before summing subtotals.\n\
         - Added golden fixtures covering EUR, JPY, and USD credit-note adjustments."
    ));

    state.update(vcx, |s, cx| {
        s.apply_bot_records(cypher_proto::BotRecords {
            work: vec![work],
            ..Default::default()
        });
        cx.notify();
    });

    vcx.update(|window, cx| {
        cx.set_reduce_motion(false);
        window.refresh();
    });
    vcx.run_until_parked();

    // Open the heavy markdown work panel and paint frame 0 of `panel_tween`.
    let t0 = Instant::now();
    shell.update(vcx, |s, cx| {
        s.open_panel(PanelItem::WorkItem("w-md-cache".into()), cx);
        if let Some(t) = s.board.panel_tween.as_mut() {
            t.started = t0;
        }
        s.motion.clock_override = Some(t0);
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let parses_after_frame0 = bots::panel_markdown_parse_count();
    let justified_misses_after_frame0 = crate::markdown::justified::justified_layout_cache_misses();

    // Advance across multiple mid-flight `panel_tween` frames: zero redundant
    // markdown parses and zero redundant CoreText `JustifiedText` shaping misses!
    for ms in [35_u64, 70, 110, 155, 190] {
        shell.update(vcx, |s, cx| {
            s.motion.clock_override = Some(t0 + Duration::from_millis(ms));
            cx.notify();
        });
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }

    assert_eq!(
        bots::panel_markdown_parse_count(),
        parses_after_frame0,
        "mid-flight panel_tween frames must hit the panel_markdown parse cache"
    );
    assert_eq!(
        crate::markdown::justified::justified_layout_cache_misses(),
        justified_misses_after_frame0,
        "mid-flight panel_tween frames at fixed panel width must hit the JustifiedText layout cache"
    );

    // At rest (no shell notify, only pulse ticks), the cached `BotPanelPane`
    // must not re-render on pulse_ticker notifications. Enabling reduce_motion
    // completes unrelated root `fade_in` AnimationElements immediately without
    // wall-clock sleeps; `ViewElement::cached` replay is independent of it.
    shell.update(vcx, |s, cx| {
        s.settle_panel_for_test();
        s.motion.clock_override = Some(t0 + Duration::from_secs(10));
        cx.notify();
    });
    vcx.update(|window, cx| {
        cx.set_reduce_motion(true);
        window.refresh();
    });
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.simulate_next_frame(cx);
    });
    vcx.run_until_parked();
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.tiles.slots[&sid].horizontal_hold,
            session::HorizontalWidthHold::Idle
        );
    });
    vcx.update(|window, cx| {
        assert_eq!(
            window.simulate_next_frame(cx),
            0,
            "settled panel at rest must not keep requesting animation frames"
        );
    });

    let pane = shell.read_with(vcx, |s, _| s.panel_pane.clone());
    let ticker = shell.read_with(vcx, |s, _| s.pulse_ticker.clone());
    let renders_at_rest = pane.read_with(vcx, |p, _| p.render_count());
    for _ in 0..3 {
        ticker.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
    }
    assert_eq!(
        pane.read_with(vcx, |p, _| p.render_count()),
        renders_at_rest,
        "pulse_ticker frames at rest must replay the cached BotPanelPane without re-rendering"
    );
}

/// Opening a live working `PanelItem::Session` in the right detail panel must
/// bypass the outer `BotPanelPane.cached()` boundary so:
/// 1. 20Hz `pulse_ticker` ticks hit `Transcript.cached()` without rebuilding
///    rows while `transcript.live` actually repaints visible loaders every tick
///    (instead of being baked frozen into `BotPanelPane`'s cached paint list).
/// 2. Unrelated `Shell` notifies and left-side workspace chat streaming do not
///    penetrate the right session's `Transcript` cache.
/// 3. Switching `WorkItem` ↔ `PanelItem::Session` and sliding `Session` shut
///    via `panel_last` leaves no stale `panel_live` slots and preserves
///    `BotPanelPane.cached()` for markdown `WorkItem` cards.
#[gpui::test]
fn right_panel_session_animates_on_pulse_without_double_caching(cx: &mut gpui::TestAppContext) {
    use bots::PanelItem;
    use cypher_doc::{MessagePart, MessageRole, MessageStatus, SessionMessageEntry};
    use cypher_proto::{SessionStatus, StepState, ToolCall, WorkKind, WorkState, WorkStep};
    use std::time::{Duration, Instant};

    let (shell, vcx, left_sid) = workspace_board(cx);
    let state = shell.read_with(vcx, |s, _| s.state.clone());

    let mut work = parallel_work(
        "w-sess-anim",
        "bob-chat",
        "Stream worker logs smoothly",
        WorkState::Running,
        Some(5_000),
        None,
    );
    work.kind = WorkKind::Orchestrate;
    work.steps = vec![WorkStep {
        id: "s1".into(),
        title: "Run worker checks".into(),
        project: Some("sp-1".into()),
        detail: None,
        state: StepState::Running,
        sessions: vec!["sess-anim-1".into()],
        note: None,
        started_at: Some(5_000),
        ended_at: None,
        session_choice: Default::default(),
    }];

    let mut worker_chat = test_chat("sess-anim-1", false);
    worker_chat.title = Some("Worker animation check".into());
    worker_chat.space_id = Some("sp-1".into());
    worker_chat.started_by = Some(cypher_proto::ChatStartedBy {
        bot_id: "bob".into(),
        work_id: Some("w-sess-anim".into()),
    });

    let now = Utc::now();
    state.update(vcx, |s, cx| {
        s.apply_spaces(vec![cypher_proto::Space {
            id: "sp-1".into(),
            name: Some("web-api".into()),
            ..crate::test_fixtures::space()
        }]);
        s.apply_chats(vec![
            test_chat("a", false),
            test_bot_chat("bob"),
            worker_chat,
        ]);
        s.apply_sessions(vec![cypher_proto::Session {
            chat_id: "sess-anim-1".into(),
            status: SessionStatus::Working,
            started_at: Some(now),
            updated_at: now,
            ..crate::test_fixtures::session()
        }]);
        s.apply_bot_records(cypher_proto::BotRecords {
            work: vec![work],
            ..Default::default()
        });
        cx.notify();
    });
    vcx.update(|window, cx| {
        cx.set_reduce_motion(true);
        window.refresh();
    });
    vcx.run_until_parked();

    let pane = shell.read_with(vcx, |s, _| s.panel_pane.clone());
    let ticker = shell.read_with(vcx, |s, _| s.pulse_ticker.clone());
    let panel_live = shell.read_with(vcx, |s, _| s.board.panel_live.clone());

    // 1. Open running WorkItem first: BotPanelPane caches it and panel_live
    //    drives its running-step loaders on pulse ticks.
    shell.update(vcx, |s, cx| {
        s.open_panel(PanelItem::WorkItem("w-sess-anim".into()), cx);
        s.settle_panel_for_test();
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    assert!(
        panel_live.has_visible_loaders(),
        "running WorkItem panel must record its visible loaders in panel_live"
    );

    // 2. Switch WorkItem -> PanelItem::Session: panel_live clears cleanly and
    //    the session's own Transcript.cached() + transcript.live take over.
    shell.update(vcx, |s, cx| {
        s.open_panel(PanelItem::Session("sess-anim-1".into()), cx);
        s.settle_panel_for_test();
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    let session_sid = shell.read_with(vcx, |s, _| {
        s.board
            .session_slot
            .expect("PanelItem::Session must create board.session_slot")
    });
    let (session_state, session_transcript) = shell.read_with(vcx, |s, _| {
        let slot = &s.tiles.slots[&session_sid];
        (slot.state.clone(), slot.transcript.clone())
    });

    session_state.update(vcx, |s, cx| {
        s.apply_transcript(vec![SessionMessageEntry {
            id: "m-sess-working".into(),
            role: MessageRole::Assistant,
            status: Some(MessageStatus::Streaming),
            parts: vec![
                MessagePart::Text {
                    id: "t-1".into(),
                    text: "Checking the build logs…".into(),
                    agent_text: None,
                },
                MessagePart::Tool {
                    id: "tool-1".into(),
                    call: ToolCall::Unknown {
                        name: "bash".into(),
                        input: Some(serde_json::json!({ "command": "cargo test" })),
                    },
                    is_error: false,
                    resolved: false,
                    output: None,
                    progress: None,
                    diff: None,
                    output_ref: None,
                    output_bytes: None,
                    diff_ref: None,
                    diff_stats: None,
                    permission: None,
                },
            ],
            ..crate::test_fixtures::entry()
        }]);
        cx.notify();
    });
    // Settle layout measurements (bottom_stack, area, viewport_size) across two frames.
    for _ in 0..2 {
        vcx.update(|window, _| window.refresh());
        vcx.run_until_parked();
    }

    let transcript_live = session_transcript
        .read_with(vcx, |t, _| t.live_layer_for_test())
        .expect("right-panel session Transcript must have an attached LiveLayer");
    assert!(
        !panel_live.has_loaders(),
        "switching WorkItem -> Session must clear stale slots from panel_live"
    );
    assert!(
        transcript_live.has_visible_loaders(),
        "working right-panel session Transcript must record visible loaders in its own LiveLayer"
    );

    // Quiet 20Hz pulse ticks: Transcript stays cached (0 rebuilds), while
    // transcript.live paints a fresh overlay frame on EVERY tick.
    let transcript_renders = session_transcript.read_with(vcx, |t, _| t.render_count());
    let overlay_frames_before = transcript_live.painted_frames();
    assert!(overlay_frames_before >= 1);
    for _ in 0..3 {
        ticker.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
    }
    assert_eq!(
        session_transcript.read_with(vcx, |t, _| t.render_count()),
        transcript_renders,
        "pulse_ticker ticks must hit Transcript.cached() without rebuilding rows"
    );
    assert_eq!(
        transcript_live.painted_frames(),
        overlay_frames_before + 3,
        "transcript.live must repaint visible loaders on every pulse_ticker frame (not frozen by outer cache)"
    );

    // Unrelated Shell notifies and left-side workspace chat streaming must NOT
    // penetrate or bust the right-panel session's Transcript cache.
    let left_state = shell.read_with(vcx, |s, _| s.tiles.slots[&left_sid].state.clone());
    shell.update(vcx, |_, cx| cx.notify());
    vcx.run_until_parked();
    left_state.update(vcx, |s, cx| {
        s.apply_transcript(vec![SessionMessageEntry {
            id: "m-left-stream".into(),
            role: MessageRole::Assistant,
            status: Some(MessageStatus::Streaming),
            parts: vec![MessagePart::Text {
                id: "t-left".into(),
                text: "Streaming update on the left primary topic.".into(),
                agent_text: None,
            }],
            ..crate::test_fixtures::entry()
        }]);
        cx.notify();
    });
    vcx.run_until_parked();
    assert_eq!(
        session_transcript.read_with(vcx, |t, _| t.render_count()),
        transcript_renders,
        "unrelated Shell notifies and left chat updates must not bust right-panel session Transcript cache"
    );
    assert!(
        transcript_live.painted_frames() > overlay_frames_before + 3,
        "right-panel session overlay must keep painting across unrelated Shell frames"
    );

    // 3. Slide Session shut via panel_last: mid-slide stays clean (no
    //    panel_live pollution), and settling disposes session_slot cleanly.
    let t0 = Instant::now();
    vcx.update(|window, cx| {
        cx.set_reduce_motion(false);
        window.refresh();
    });
    vcx.run_until_parked();
    shell.update(vcx, |s, cx| {
        s.motion.clock_override = Some(t0);
        s.close_panel(cx);
        if let Some(t) = s.board.panel_tween.as_mut() {
            t.started = t0;
        }
        s.motion.clock_override = Some(t0 + Duration::from_millis(60));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    shell.read_with(vcx, |s, _| {
        assert_eq!(
            s.board.panel_last,
            Some(PanelItem::Session("sess-anim-1".into()))
        );
        assert!(s.board.session_slot.is_some());
    });
    assert!(
        !panel_live.has_loaders(),
        "sliding PanelItem::Session shut via panel_last must not record loaders into panel_live"
    );

    shell.update(vcx, |s, cx| {
        s.motion.clock_override = Some(t0 + Duration::from_secs(5));
        cx.notify();
    });
    vcx.update(|window, cx| {
        cx.set_reduce_motion(true);
        window.refresh();
    });
    vcx.run_until_parked();
    shell.read_with(vcx, |s, _| {
        assert_eq!(s.board.panel_last, None);
        assert!(s.board.session_slot.is_none());
    });
    assert!(!panel_live.has_loaders());

    // 4. Switch back to WorkItem: BotPanelPane.cached() still replays cleanly
    //    on pulse ticks and panel_live repaints its running-step loaders.
    shell.update(vcx, |s, cx| {
        s.open_panel(PanelItem::WorkItem("w-sess-anim".into()), cx);
        s.settle_panel_for_test();
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();

    assert!(panel_live.has_visible_loaders());
    let pane_renders = pane.read_with(vcx, |p, _| p.render_count());
    let panel_frames_before = panel_live.painted_frames();
    for _ in 0..3 {
        ticker.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
    }
    assert_eq!(
        pane.read_with(vcx, |p, _| p.render_count()),
        pane_renders,
        "switching back to WorkItem must preserve BotPanelPane.cached() replay on pulse ticks"
    );
    assert_eq!(
        panel_live.painted_frames(),
        panel_frames_before + 3,
        "panel_live must animate WorkItem loaders on every pulse tick after returning from Session"
    );
}
