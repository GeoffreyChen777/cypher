use super::*;

/// Flatten inline runs into shaped-text inputs. Pure given a theme.
fn flatten_runs(runs: &[InlineRun], theme: &Theme, bold_default: bool) -> FlatText {
    flatten_runs_weighted(
        runs,
        theme,
        if bold_default {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        },
    )
}

use crate::markdown::parser::InlineStyle;

#[test]
fn stale_spans_still_cover_the_line_on_char_boundaries() {
    // The editor paints the previous parse until the re-highlight lands:
    // after a deletion its spans overrun the line, after typing CJK they
    // end mid-character. Either used to panic inside gpui's layout.
    let theme = Theme::dark();
    let mono = theme.mono();
    let span = |range: Range<usize>| HighlightSpan {
        range,
        kind: HighlightKind::Keyword,
    };
    for (line, spans) in [
        ("fn", vec![span(0..2), span(3..9)]),
        ("f", vec![span(0..2)]),
        ("你x", vec![span(0..1), span(1..4)]),
        ("aéb", vec![span(2..3), span(1..2)]),
        ("", vec![span(0..5)]),
    ] {
        let runs = runs_for_syntax_line(line, &spans, &mono, &theme);
        assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), line.len());
        let mut at = 0;
        for run in &runs {
            at += run.len;
            assert!(line.is_char_boundary(at), "{line:?}: {at}");
        }
    }
}

#[test]
fn fenced_code_runs_cover_literal_newlines_tabs_and_unicode() {
    let theme = Theme::dark();
    for code in [
        "",
        "\n",
        "x\n\n",
        "\tlet café = \"你好\";\n\n    return café;",
    ] {
        let flat = flatten_code(code, None, &theme);
        assert_eq!(flat.text.as_ref(), code);
        assert_eq!(
            flat.runs.iter().map(|run| run.len).sum::<usize>(),
            code.len()
        );
        assert!(flat.links.is_empty());
        assert!(flat.code_ranges.is_empty());
    }
    let code = "let x = 1;\n\nreturn x;";
    let highlights = vec![
        vec![HighlightSpan {
            range: 0..3,
            kind: HighlightKind::Keyword,
        }],
        vec![],
        vec![HighlightSpan {
            range: 0..6,
            kind: HighlightKind::Keyword,
        }],
    ];
    let flat = flatten_code(code, Some(&highlights), &theme);
    assert_eq!(
        flat.runs.iter().map(|run| run.len).sum::<usize>(),
        code.len()
    );
    assert_eq!(
        flat.runs[0].color,
        theme.syntax.color(HighlightKind::Keyword)
    );
    let mut offset = 0;
    let return_offset = code.find("return").unwrap();
    for run in &flat.runs {
        if offset == return_offset {
            assert_eq!(run.len, 6);
            assert_eq!(run.color, theme.syntax.color(HighlightKind::Keyword));
        }
        offset += run.len;
    }
}

#[gpui::test]
fn fenced_code_drag_selects_across_blank_lines_and_reports_exact_quote(
    cx: &mut gpui::TestAppContext,
) {
    use crate::markdown::selection;
    use gpui::MouseButton;
    let _guard = selection::tests::state_lock();
    let scope = selection::next_side_chat_scope();
    let code = concat!(
        "let answer = 42;\n\n    println!(\"你好\");\n",
        "let long_line = \"012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789\";\n",
    );
    let settled = Rc::new(RefCell::new(None));
    struct CodeView {
        scope: selection::SelectionScope,
        code: &'static str,
        settled: Rc<RefCell<Option<selection::SelectionSnapshot>>>,
    }
    impl gpui::Render for CodeView {
        fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
            let theme = Theme::of(cx).clone();
            let mut opts = RenderOptions::settled("selection-code".into());
            opts.scope = self.scope;
            let captured = self.settled.clone();
            opts.selection = Some(SelectionUi {
                on_started: Rc::new(|_, _| {}),
                on_cleared: Rc::new(|_, _| {}),
                on_settled: Rc::new(move |snapshot, _, _, _| {
                    *captured.borrow_mut() = Some(snapshot);
                }),
            });
            div()
                .w(px(380.0))
                .child(selection_frame_reset(self.scope))
                .child(render_code_block(
                    Some("rust"),
                    self.code,
                    BlockCtx::top(0, &opts, &theme),
                    None,
                ))
        }
    }
    cx.update(|cx| cx.set_global(Theme::dark()));
    let window = cx.open_window(gpui::size(px(500.0), px(300.0)), |_, _| CodeView {
        scope,
        code,
        settled: settled.clone(),
    });
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
    });
    let layout = REGISTRY.with(|registry| {
        let registry = registry.borrow();
        let entries = &registry[&scope];
        assert_eq!(
            entries.len(),
            1,
            "one source model, not disconnected code rows"
        );
        assert_eq!(entries[0].text.as_ref(), code);
        entries[0].layout.clone()
    });
    let from = code.find("answer").unwrap();
    let to = code.find("你好").unwrap() + "你好".len();
    assert!(layout.bounds().size.width > px(380.0));
    assert_eq!(layout.line_layouts().len(), code.split('\n').count());
    let point_for = |index| {
        layout.position_for_index(index).unwrap() + point(px(0.1), layout.line_height() / 2.0)
    };
    let start = point_for(from);
    let end = point_for(to);
    visual.simulate_mouse_down(start, MouseButton::Left, Default::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Default::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Default::default());
    let expected = &code[from..to];
    assert_eq!(selection::selected_text().as_deref(), Some(expected));
    assert_eq!(settled.borrow().as_ref().unwrap().text, expected);
    assert!(range_rects(&layout, &(from..to), 0.0, 0.0).len() >= 2);

    // Reverse dragging must yield the same bytes and preserve indentation.
    visual.simulate_mouse_down(end, MouseButton::Left, Default::default());
    visual.simulate_mouse_move(start, MouseButton::Left, Default::default());
    visual.simulate_mouse_up(start, MouseButton::Left, Default::default());
    assert_eq!(selection::selected_text().as_deref(), Some(expected));

    // Horizontal scroll must move the actual selectable glyph geometry,
    // not just the syntax paint; long lines remain unwrapped.
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: point(px(200.0), end.y),
        delta: gpui::ScrollDelta::Pixels(point(px(-100.0), px(0.0))),
        modifiers: Default::default(),
        touch_phase: gpui::TouchPhase::Moved,
    });
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
    });
    let scrolled = REGISTRY.with(|registry| registry.borrow()[&scope][0].layout.clone());
    assert!(scrolled.bounds().origin.x < layout.bounds().origin.x);
    let from = code.find("0123456789").unwrap() + 20;
    let to = from + 10;
    let inset = point(px(0.1), scrolled.line_height() / 2.0);
    let start = scrolled.position_for_index(from).unwrap() + inset;
    let end = scrolled.position_for_index(to).unwrap() + inset;
    visual.simulate_mouse_down(start, MouseButton::Left, Default::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Default::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Default::default());
    assert_eq!(selection::selected_text().as_deref(), Some(&code[from..to]));

    visual.simulate_event(gpui::MouseDownEvent {
        position: start,
        modifiers: Default::default(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_mouse_up(start, MouseButton::Left, Default::default());
    let digits = code.split('"').nth(3).unwrap();
    assert_eq!(selection::selected_text().as_deref(), Some(digits));
    // Hidden overflow must not steal a click beside the code block.
    visual.simulate_click(point(px(420.0), start.y), Default::default());
    assert!(selection::selected_text().is_none());
    selection::clear(scope);
}

#[gpui::test]
fn shielded_overlay_keeps_presses_out_of_the_text_beneath(cx: &mut gpui::TestAppContext) {
    use crate::markdown::selection;
    use gpui::MouseButton;
    let _guard = selection::tests::state_lock();
    let below = selection::next_side_chat_scope();
    let own = selection::next_question_scope();
    const BELOW: &str = "alpha bravo charlie delta echo foxtrot golf hotel";
    const OVERLAY_LEFT: f32 = 160.0;
    struct Layers {
        below: selection::SelectionScope,
        own: selection::SelectionScope,
    }
    impl gpui::Render for Layers {
        fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
            let theme = Theme::of(cx).clone();
            // A transcript line, and a composer floating over its right half
            // with selectable text of its own (the question card).
            div()
                .relative()
                .size_full()
                .child(selection_frame_reset(self.below))
                .child(selectable_plain_text(
                    self.below,
                    "below".into(),
                    BELOW.into(),
                    &theme,
                ))
                .child(
                    shield_selection(div())
                        .absolute()
                        .top_0()
                        .left(px(OVERLAY_LEFT))
                        .right_0()
                        .h(px(120.0))
                        .flex()
                        .flex_col()
                        .justify_end()
                        .child(selection_frame_reset(self.own))
                        .child(selectable_plain_text(
                            self.own,
                            "own".into(),
                            "india juliett".into(),
                            &theme,
                        )),
                )
        }
    }
    cx.update(|cx| cx.set_global(Theme::dark()));
    let window = cx.open_window(gpui::size(px(600.0), px(200.0)), |_, _| Layers {
        below,
        own,
    });
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
    });
    let layout_of = |scope: selection::SelectionScope| {
        REGISTRY.with(|registry| registry.borrow()[&scope][0].layout.clone())
    };
    let point_in = |layout: &gpui::TextLayout, index| {
        layout.position_for_index(index).unwrap() + point(px(1.0), layout.line_height() / 2.0)
    };
    let double_click = |visual: &mut gpui::VisualTestContext, position| {
        visual.simulate_event(gpui::MouseDownEvent {
            position,
            modifiers: Default::default(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        visual.simulate_mouse_up(position, MouseButton::Left, Default::default());
    };
    let below_layout = layout_of(below);
    let alpha = point_in(&below_layout, 0);
    let golf = point_in(&below_layout, BELOW.find("golf").unwrap());
    let hotel = point_in(&below_layout, BELOW.find("hotel").unwrap());
    assert!(alpha.x < px(OVERLAY_LEFT) && golf.x > px(OVERLAY_LEFT + 10.0));

    // Uncovered text selects as before.
    double_click(&mut visual, alpha);
    assert_eq!(selection::selected_text().as_deref(), Some("alpha"));
    // A double click or a drag on the overlay never reaches the text under
    // it, though it still drops that text's selection like a press elsewhere.
    double_click(&mut visual, golf);
    assert_eq!(selection::selected_text(), None);
    visual.simulate_mouse_down(golf, MouseButton::Left, Default::default());
    visual.simulate_mouse_move(hotel, MouseButton::Left, Default::default());
    visual.simulate_mouse_up(hotel, MouseButton::Left, Default::default());
    assert_eq!(selection::selected_text(), None);
    // The overlay's own text, painted after its shield, still selects.
    let own_layout = layout_of(own);
    double_click(&mut visual, point_in(&own_layout, "india ".len()));
    assert_eq!(selection::selected_text().as_deref(), Some("juliett"));
    selection::clear(own);
}

#[test]
fn clipped_long_line_cannot_start_selection_in_the_other_diff_column() {
    let text = Bounds::new(point(px(-80.0), px(0.0)), gpui::size(px(900.0), px(21.0)));
    let left_column = Bounds::new(point(px(0.0), px(0.0)), gpui::size(px(200.0), px(300.0)));
    let visible = text.intersect(&left_column);
    assert!(text.contains(&point(px(250.0), px(10.0))));
    assert!(!visible.contains(&point(px(250.0), px(10.0))));
    assert!(visible.contains(&point(px(100.0), px(10.0))));
}
#[test]
fn inline_colors_preserve_prose_fenced_code_and_default_washes() {
    for mut theme in [Theme::dark(), Theme::light()] {
        // Defaults: the body ink on a neutral wash, not the mention chips'
        // emerald.
        assert_eq!(inline_code_text(&theme), theme.text);
        assert_ne!(inline_code_text(&theme), theme.code_text);
        assert_ne!(inline_code_wash(&theme), theme.code_wash);
        let plain_code_color = code_block_theme(&theme).text;
        let fenced_background = code_block_background(&theme);
        let foreground = gpui::rgb(0xaa2266).into();
        let background = gpui::rgb(0xeeeedd).into();
        theme.inline_code_text = Some(foreground);
        theme.inline_code_background = Some(background);
        assert_eq!(inline_code_text(&theme), foreground);
        assert_eq!(inline_code_wash(&theme), background);
        assert_eq!(code_block_theme(&theme).text, plain_code_color);
        assert_eq!(code_block_background(&theme), fenced_background);
        let code_run = InlineRun {
            text: "inline".into(),
            style: InlineStyle {
                code: true,
                ..Default::default()
            },
        };
        let flat = flatten_runs(&[code_run], &theme, false);
        assert_eq!(flat.runs[0].color, foreground);
        assert_eq!(flat.code_ranges, vec![0..6]);
        let prose = flatten_runs(
            &[InlineRun {
                text: "prose".into(),
                style: InlineStyle::default(),
            }],
            &theme,
            false,
        );
        assert_eq!(prose.runs[0].color, theme.text);
    }
}

#[test]
fn runs_text_matches_the_flattened_text() {
    // The find index counts over `runs_text`; the painter highlights over
    // the flattened `FlatText`. If these two ever disagree the match
    // ordinals drift and the wrong hit lights up, so pin them together
    // over the boundaries that make the two differ: empty runs (dropped)
    // and prose/code transitions (a thin space is inserted OUTSIDE the
    // code range).
    let code = |text: &str| InlineRun {
        text: text.into(),
        style: InlineStyle {
            code: true,
            ..Default::default()
        },
    };
    let prose = |text: &str| InlineRun {
        text: text.into(),
        style: InlineStyle::default(),
    };
    let theme = Theme::dark();
    for runs in [
        vec![],
        vec![prose("plain prose")],
        vec![code("cypher")],
        vec![prose("call "), code("cypher"), prose(" twice")],
        // Adjacent code runs merge into one wash but no margin between.
        vec![code("cy"), code("pher"), prose(" done")],
        // Empty runs never reach the text.
        vec![prose(""), prose("a"), code(""), code("b"), prose("")],
    ] {
        assert_eq!(
            runs_text(&runs),
            flatten_runs(&runs, &theme, false).text.as_ref(),
        );
    }
}

#[test]
fn file_references_flatten_to_chips_that_copy_as_written() {
    let code = |text: &str| InlineRun {
        text: text.into(),
        style: InlineStyle {
            code: true,
            ..Default::default()
        },
    };
    let prose = |text: &str| InlineRun {
        text: text.into(),
        style: InlineStyle::default(),
    };
    let theme = Theme::dark();
    let runs = vec![
        prose("saved ("),
        code("utils/checkpointing/processors/file.py:69-73"),
        prose("), matched by "),
        code("identity()"),
        prose(" in "),
        code("file.py:128-131"),
    ];
    let flat = flatten_runs_math(&runs, &theme, FontWeight::NORMAL, 14.0, None, true);
    // Find counts over the same text the chips render.
    assert_eq!(runs_text(&runs), flat.text.as_ref());
    let glue = crate::markdown::code_ref::ICON_GLUE;
    let tail = crate::markdown::code_ref::CHIP_TAIL;
    let shown: Vec<&str> = flat
        .refs
        .iter()
        .map(|chip| &flat.text[chip.range.clone()])
        .collect();
    assert_eq!(
        shown,
        [
            format!("{glue}file.py:69-73{tail}"),
            format!("{glue}file.py:128-131{tail}"),
        ]
    );
    // The box is measured from the glue and the label, not the tail.
    assert_eq!(
        &flat.text[flat.refs[0].boxed()],
        format!("{glue}file.py:69-73")
    );
    // Identifiers stay inline code; chips are not code washes.
    assert_eq!(flat.code_ranges.len(), 1);
    assert_eq!(&flat.text[flat.code_ranges[0].clone()], "identity()");
    // Each chip copies as the reference the agent wrote; the thin margins
    // beside code copy as nothing.
    let sources = flat.copy_sources.as_deref().unwrap();
    let chips: Vec<_> = sources.iter().filter(|(_, s)| !s.is_empty()).collect();
    assert_eq!(chips.len(), 2);
    assert_eq!(chips[0].0, flat.refs[0].range);
    assert_eq!(chips[0].1, "utils/checkpointing/processors/file.py:69-73");
    assert_eq!(chips[1].1, "file.py:128-131");
    let copied = |flat: &FlatText| {
        let subs = flat.copy_sources.as_deref().unwrap_or_default();
        crate::markdown::selection::substitute(&flat.text, &(0..flat.text.len()), subs)
    };
    assert_eq!(
        copied(&flat),
        "saved (utils/checkpointing/processors/file.py:69-73), matched by identity() in file.py:128-131"
    );
    // Without chips the same runs stay plain inline code, and copy as the
    // runs' own text.
    let plain = flatten_runs_math(&runs, &theme, FontWeight::NORMAL, 14.0, None, false);
    assert!(plain.refs.is_empty());
    assert_eq!(plain.code_ranges.len(), 3);
    assert!(plain.text.contains(INLINE_CODE_MARGIN));
    assert_eq!(
        copied(&plain),
        runs.iter().map(|run| run.text.as_str()).collect::<String>()
    );
}

#[test]
fn block_match_counts_walk_every_rendered_element() {
    let runs = |text: &str| {
        vec![InlineRun {
            text: text.into(),
            style: InlineStyle::default(),
        }]
    };
    assert_eq!(count_block_matches(&Block::Rule, "x"), 0);
    assert_eq!(
        count_block_matches(
            &Block::Paragraph {
                runs: runs("x y x")
            },
            "x"
        ),
        2
    );
    assert_eq!(
        count_block_matches(
            &Block::CodeBlock {
                language: None,
                code: "let x = x;\nreturn x;".into(),
                closed: true,
            },
            "x"
        ),
        3
    );
    // Nested blocks recurse; table header and body cells both count.
    let nested = Block::List {
        ordered_start: None,
        items: vec![
            vec![Block::Paragraph { runs: runs("x") }],
            vec![Block::BlockQuote {
                children: vec![Block::Heading {
                    level: 2,
                    runs: runs("x x"),
                }],
            }],
        ],
    };
    assert_eq!(count_block_matches(&nested, "x"), 3);
    let table = Block::Table {
        header: vec![runs("x"), runs("y")],
        rows: vec![vec![runs("x x"), runs("y")], vec![runs("x")]],
        align: Vec::new(),
    };
    assert_eq!(count_block_matches(&table, "x"), 4);
}

#[test]
fn inline_color_changes_refresh_cached_runs() {
    let cache = Rc::new(RefCell::new(RenderCache::default()));
    let mut opts = RenderOptions::settled("inline-color-cache".into());
    opts.cache = Some(cache);
    let runs = [InlineRun {
        text: "value".into(),
        style: InlineStyle {
            code: true,
            ..Default::default()
        },
    }];
    let mut theme = Theme::dark();
    theme.text_style_revision = 1;
    let before = flatten_cached(&runs, FontWeight::NORMAL, 14.0, 0, 0, &opts, &theme, None);
    theme.inline_code_text = Some(gpui::rgb(0xffcc88).into());
    theme.inline_code_background = Some(gpui::rgb(0x332200).into());
    theme.text_style_revision = 2;
    let after = flatten_cached(&runs, FontWeight::NORMAL, 14.0, 0, 0, &opts, &theme, None);
    assert!(!Rc::ptr_eq(&before, &after));
    assert_eq!(after.runs[0].color, theme.inline_code_text.unwrap());
    assert_eq!(
        before.code_ranges, after.code_ranges,
        "color changes must not alter layout"
    );
    assert_eq!(before.text, after.text);
}

#[test]
fn code_block_base_color_preserves_colored_syntax_and_other_renderers() {
    for mut theme in [Theme::dark(), Theme::light()] {
        let plate = match theme.appearance {
            crate::kit::theme::Appearance::Dark => theme.ink(0.035),
            crate::kit::theme::Appearance::Light => gpui::hsla(0.0, 0.0, 1.0, 0.5),
        };
        assert_eq!(code_block_background(&theme), plate);
        let foreground = gpui::rgb(0x6655aa).into();
        theme.code_block_text = Some(foreground);
        theme.code_block_background = Some(gpui::rgb(0xf0f0f0).into());
        let code = code_block_theme(&theme);
        assert_eq!(
            code_block_background(&theme),
            theme.code_block_background.unwrap()
        );
        for kind in [
            HighlightKind::Variable,
            HighlightKind::Parameter,
            HighlightKind::Operator,
            HighlightKind::Punctuation,
            HighlightKind::Embedded,
        ] {
            assert_eq!(token_color(kind, &code), foreground);
            assert_eq!(token_color(kind, &theme), theme.text);
        }
        for kind in [
            HighlightKind::Keyword,
            HighlightKind::String,
            HighlightKind::Comment,
            HighlightKind::Number,
            HighlightKind::Function,
            HighlightKind::Type,
            HighlightKind::Boolean,
            HighlightKind::VariableSpecial,
        ] {
            assert_eq!(token_color(kind, &code), token_color(kind, &theme));
        }
        let spans = [
            HighlightSpan {
                range: 0..3,
                kind: HighlightKind::Keyword,
            },
            HighlightSpan {
                range: 4..7,
                kind: HighlightKind::Variable,
            },
            HighlightSpan {
                range: 8..11,
                kind: HighlightKind::String,
            },
        ];
        let mono = theme.mono();
        let runs = runs_for_syntax_line("abc def ghi", &spans, &mono, &code);
        assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), 11);
        assert_eq!(
            runs.iter().map(|r| r.color).collect::<Vec<_>>(),
            vec![
                theme.syntax.keyword,
                foreground,
                foreground,
                foreground,
                theme.syntax.string,
            ]
        );
        let ordinary = runs_for_syntax_line("plain", &[], &mono, &theme);
        assert_eq!(
            ordinary[0].color, theme.text,
            "generic/diff rendering must not use the fenced override"
        );
        // Inline code is never set in the fenced scope: the prose theme
        // keeps the body ink for it, whatever the fence's override.
        assert_eq!(inline_code_text(&theme), theme.text);
        assert_ne!(code.text, theme.text);
    }
}

#[test]
fn code_color_change_rebuilds_cached_code_runs() {
    let cache = Rc::new(RefCell::new(RenderCache::default()));
    let mut opts = RenderOptions::settled("code-color-cache".into());
    opts.cache = Some(cache.clone());
    let mut theme = Theme::dark();
    theme.text_style_revision = 1;
    theme.code_block_text = Some(gpui::rgb(0xffccaa).into());
    let _ = render_code_block(None, "plain", BlockCtx::top(0, &opts, &theme), None);
    let key = (opts.row_key.clone(), 0, 0);
    let before = cache.borrow().code[&key].clone();
    theme.text_style_revision = 2;
    theme.code_block_text = Some(gpui::rgb(0xaaccff).into());
    let _ = render_code_block(None, "plain", BlockCtx::top(0, &opts, &theme), None);
    let after = cache.borrow().code[&key].clone();
    assert!(!Rc::ptr_eq(&before, &after));
    assert_eq!(before.flat.runs[0].color, gpui::rgb(0xffccaa).into());
    assert_eq!(after.flat.runs[0].color, theme.code_block_text.unwrap());
}

#[test]
fn chat_style_revision_invalidates_cached_fonts_and_colors() {
    let cache = Rc::new(RefCell::new(RenderCache::default()));
    let mut opts = RenderOptions::settled("style-cache".into());
    opts.cache = Some(cache.clone());
    let runs = vec![InlineRun {
        text: "link".into(),
        style: InlineStyle {
            link: Some("https://example.com".into()),
            ..Default::default()
        },
    }];
    let mut old = Theme::dark();
    old.text_style_revision = 1;
    let before = flatten_cached(&runs, FontWeight::NORMAL, 14.0, 0, 0, &opts, &old, None);
    let mut new = old.clone();
    new.text_style_revision = 2;
    new.font_sans = "Test Serif".into();
    new.markdown_link = Some(gpui::rgb(0x3388cc).into());
    let after = flatten_cached(&runs, FontWeight::NORMAL, 14.0, 0, 0, &opts, &new, None);
    assert!(!Rc::ptr_eq(&before, &after));
    assert_eq!(after.runs[0].font.family.as_ref(), "Test Serif");
    assert_eq!(after.runs[0].color, new.markdown_link.unwrap());
    assert_eq!(before.runs[0].font.family, old.font_sans);
}

#[test]
fn code_line_runs_cover_exactly() {
    let theme = Theme::dark();
    let mono = theme.mono();
    let line = r#"let x = "hi"; // done"#;
    let document = cypher_syntax::highlight(cypher_syntax::HighlightRequest {
        source: line,
        path: None,
        fence_tag: Some("rust"),
    })
    .unwrap();
    let runs = runs_for_syntax_line(line, &document.lines[0], &mono, &theme);
    let total: usize = runs.iter().map(|r| r.len).sum();
    assert_eq!(total, line.len());
    assert!(
        runs.iter().all(|r| r.font == mono),
        "highlight must not change fonts"
    );
    // At least one non-plain color made it through.
    assert!(runs.iter().any(|r| r.color != theme.text));
}

#[test]
fn tree_sitter_runs_are_rich_and_paint_only() {
    let theme = Theme::dark();
    let mono = theme.mono();
    let line = "let widget = build!(42);";
    let document = cypher_syntax::highlight(cypher_syntax::HighlightRequest {
        source: line,
        path: None,
        fence_tag: Some("rust"),
    })
    .unwrap();
    let runs = runs_for_syntax_line(line, &document.lines[0], &mono, &theme);
    assert_eq!(runs.iter().map(|run| run.len).sum::<usize>(), line.len());
    assert!(runs.iter().all(|run| run.font == mono));
    let colors = runs.iter().map(|run| run.color).collect::<Vec<_>>();
    assert!(colors.contains(&theme.syntax.keyword));
    assert!(colors.contains(&theme.syntax.macro_name));
    assert!(colors.contains(&theme.syntax.number));
}

#[test]
fn code_line_runs_with_no_tokens_are_one_plain_run() {
    let theme = Theme::dark();
    let mono = theme.mono();
    let runs = runs_for_syntax_line("plain text", &[], &mono, &theme);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].len, 10);
}

#[test]
fn flatten_collects_and_merges_inline_code_ranges() {
    let theme = Theme::dark();
    let code = |text: &str| InlineRun {
        text: text.into(),
        style: InlineStyle {
            code: true,
            ..Default::default()
        },
    };
    let plain = |text: &str| InlineRun {
        text: text.into(),
        style: InlineStyle::default(),
    };
    let flat = flatten_runs(
        &[
            plain("use "),
            code("foo"),
            code("()"),
            plain(" and "),
            code("bar"),
        ],
        &theme,
        false,
    );
    // Thin margins separate code from prose without entering the wash;
    // adjacent code runs still merge into ONE box.
    assert_eq!(flat.text, "use \u{2009}foo()\u{2009} and \u{2009}bar");
    assert_eq!(flat.code_ranges, vec![7..12, 23..26]);
    // Code text is the inline-code ink (the body ink by default); the
    // square run background is gone (the rounded wash is painted by the
    // canvas underlay instead).
    assert_eq!(flat.runs[2].color, inline_code_text(&theme));
    assert_eq!(flat.runs[2].color, theme.text);
    assert_eq!(flat.runs[2].background_color, None);
    assert_eq!(flat.runs[0].color, theme.text);
}

#[test]
fn code_palette_is_colored_and_shared() {
    // Transcript code blocks paint the soft hues (rose keyword,
    // green string, amber number); comments stay faint neutral.
    let theme = Theme::dark();
    assert_ne!(token_color(HighlightKind::Keyword, &theme), theme.text);
    assert_ne!(
        token_color(HighlightKind::String, &theme),
        token_color(HighlightKind::Keyword, &theme)
    );
    assert_ne!(token_color(HighlightKind::Comment, &theme), theme.text);
}

#[test]
fn flatten_runs_maps_links_and_styles() {
    let theme = Theme::dark();
    let runs = vec![
        InlineRun {
            text: "go ".into(),
            style: InlineStyle::default(),
        },
        InlineRun {
            text: "here".into(),
            style: InlineStyle {
                link: Some("https://x.dev".into()),
                ..Default::default()
            },
        },
        InlineRun {
            text: " now".into(),
            style: InlineStyle {
                bold: true,
                ..Default::default()
            },
        },
    ];
    let flat = flatten_runs(&runs, &theme, false);
    assert_eq!(flat.text, "go here now");
    assert_eq!(flat.links, vec![(3..7, "https://x.dev".to_string())]);
    let total: usize = flat.runs.iter().map(|r| r.len).sum();
    assert_eq!(total, flat.text.len());
    // Links stay monochrome (foreground + underline), never accent-tinted.
    assert_eq!(flat.runs[1].color, theme.text);
    assert!(flat.runs[1].underline.is_some());
    assert_eq!(flat.runs[2].font.weight, FontWeight::SEMIBOLD);
}

/// Model GPUI's upstream affinity at a soft-wrap boundary: byte 5 is
/// reported at the end of row 0, while byte 6 is on row 1.
fn wrapped_position(ix: usize) -> Option<gpui::Point<gpui::Pixels>> {
    (ix <= 9).then(|| {
        if ix <= 5 {
            point(px(ix as f32 * 10.0), px(0.0))
        } else {
            point(px((ix - 5) as f32 * 10.0), px(22.0))
        }
    })
}

fn wrapped_range_rects(range: Range<usize>) -> Vec<Bounds<gpui::Pixels>> {
    range_rects_with_positions(
        Bounds::new(point(px(0.0), px(0.0)), size(px(50.0), px(44.0))),
        px(22.0),
        &range,
        0.0,
        0.0,
        wrapped_position,
    )
}

#[test]
fn inline_code_wash_is_neutral_ink_on_both_themes() {
    let light = inline_code_wash(&Theme::light());
    assert_eq!(rgba8(light), (0, 0, 0, 15)); // black 6%
    let dark = inline_code_wash(&Theme::dark());
    assert_eq!(rgba8(dark), (255, 255, 255, 20)); // white 8%
    for theme in [Theme::light(), Theme::dark()] {
        assert_eq!(inline_code_wash(&theme).s, 0.0, "no hue");
    }
}

#[test]
fn code_box_is_125em_of_the_code_size_and_centred_on_the_code_text() {
    let code_size = code_size_in(14.0);
    assert!((code_size - 12.04).abs() < 1e-4);
    // A prose line (ascent 13, descent 3) in a 22px box: baseline at 16.
    // Code with ascent 11, descent 3 spans 5..19, centre 12.
    let line = (13.0, 3.0);
    let code = (11.0, 3.0);
    let (top, height) = code_box_band(22.0, line, code, code_size);
    assert!((height - code_size * CODE_BOX_EM).abs() < 1e-4);
    assert!((top + height / 2.0 - 12.0).abs() < 1e-4, "centred: {top}");
    // A taller line box adds air around the box; its height and its place
    // on the code text stay (the baseline moves by half the extra height).
    let (tall_top, tall_height) = code_box_band(32.0, line, code, code_size);
    assert_eq!(tall_height, height);
    assert!((tall_top - (top + 5.0)).abs() < 1e-4);
    // The box never leaves a line tighter than itself.
    let (tight_top, tight_height) = code_box_band(12.0, line, code, code_size);
    assert_eq!((tight_top, tight_height), (0.0, 12.0));
}

#[test]
fn a_code_only_line_moves_down_onto_the_prose_baseline() {
    // Code alone (ascent 11, descent 3) under prose metrics (13, 3.5): with
    // the prose strut the line's metrics would be (13, 3.5), whose baseline
    // sits (13 - 3.5 - (11 - 3)) / 2 = 0.75px lower.
    assert!((strut_offset((11.0, 3.0), (13.0, 3.5)) - 0.75).abs() < 1e-4);
    // Text already holding the prose (or larger) needs no move.
    assert_eq!(strut_offset((13.0, 3.5), (13.0, 3.5)), 0.0);
    assert_eq!(strut_offset((20.0, 5.0), (13.0, 3.5)), 0.0);
}

#[test]
fn inline_code_and_chips_are_sized_runs_at_code_scale() {
    let theme = Theme::dark();
    let runs = [
        InlineRun {
            text: "see ".into(),
            style: InlineStyle::default(),
        },
        InlineRun {
            text: "foo()".into(),
            style: InlineStyle {
                code: true,
                ..Default::default()
            },
        },
        InlineRun {
            text: " in ".into(),
            style: InlineStyle::default(),
        },
        InlineRun {
            text: "crates/ui/src/lib.rs:12".into(),
            style: InlineStyle {
                code: true,
                ..Default::default()
            },
        },
    ];
    for size in [14.0, 20.0] {
        let code = Some(px(size * CODE_SCALE));
        let flat = flatten_runs_math(&runs, &theme, FontWeight::NORMAL, size, None, true);
        let code_at = flat.text.find("foo()").unwrap();
        assert_eq!(run_at(&flat, code_at).font_size, code);
        // Prose and the thin margins beside code stay at the text's size.
        assert_eq!(run_at(&flat, 0).font_size, None);
        assert_eq!(run_at(&flat, code_at - 1).font_size, None);
        assert_eq!(run_at(&flat, code_at + "foo()".len()).font_size, None);
        // The whole chip — glue, name, suffix, tail — is at the code size.
        let chip = &flat.refs[0];
        let mut at = chip.range.start;
        while at < chip.range.end {
            let run = run_at(&flat, at);
            assert_eq!(run.font_size, code, "chip run at {at}");
            at += run.len.max(1);
        }
    }
    assert!((CODE_SCALE - 0.86).abs() < f32::EPSILON);
}

#[test]
fn range_starting_at_soft_wrap_includes_first_glyph() {
    let rects = wrapped_range_rects(5..9);
    assert_eq!(rects.len(), 1);
    assert_eq!(rects[0].origin, point(px(0.0), px(22.0)));
    assert_eq!(rects[0].size, size(px(40.0), px(22.0)));
}

#[test]
fn range_crossing_soft_wrap_includes_first_continuation_glyph() {
    let rects = wrapped_range_rects(2..9);
    assert_eq!(rects.len(), 2);
    assert_eq!(rects[0].origin, point(px(20.0), px(0.0)));
    assert_eq!(rects[0].size, size(px(30.0), px(22.0)));
    assert_eq!(rects[1].origin, point(px(0.0), px(22.0)));
    assert_eq!(rects[1].size, size(px(40.0), px(22.0)));
}

#[test]
fn table_columns_floor_and_padding() {
    // A short column keeps its content width (floored at MIN_COLUMN_CONTENT
    // + padding); a wide one may wrap but no narrower than minColumnWidth.
    let geo = table_columns(&[10.0, 200.0]);
    assert_eq!(geo.naturals, vec![72.0, 224.0]); // 48+24, 200+24
    assert_eq!(geo.minimums, vec![72.0, 96.0]);
    assert_eq!(geo.min_table_width, 168.0);
}

#[test]
fn table_columns_are_content_proportional_not_equal() {
    let geo = table_columns(&[300.0, 60.0, 60.0]);
    // Flex grow factors are the naturals — a prose column gets a larger
    // share than short ones (not equal thirds).
    assert!(geo.naturals[0] > 3.0 * geo.naturals[1] * 0.9);
    assert_eq!(geo.naturals[1], geo.naturals[2]);
}

#[test]
fn table_header_flattens_at_weight_700() {
    let theme = Theme::dark();
    let runs = vec![InlineRun {
        text: "Header".into(),
        style: InlineStyle::default(),
    }];
    let flat = flatten_runs_weighted(&runs, &theme, TABLE_HEADER_WEIGHT);
    assert_eq!(flat.runs[0].font.weight, FontWeight::BOLD);
    // Strong runs inside a 700 header stay 700 (never drop to semibold).
    let bold_runs = vec![InlineRun {
        text: "Strong".into(),
        style: InlineStyle {
            bold: true,
            ..Default::default()
        },
    }];
    let flat = flatten_runs_weighted(&bold_runs, &theme, TABLE_HEADER_WEIGHT);
    assert_eq!(flat.runs[0].font.weight, FontWeight::BOLD);
}

#[test]
fn adjacent_same_link_runs_merge_into_one_range() {
    let theme = Theme::dark();
    let style = InlineStyle {
        link: Some("https://x.dev".into()),
        ..Default::default()
    };
    let runs = vec![
        InlineRun {
            text: "bold".into(),
            style: InlineStyle {
                bold: true,
                ..style.clone()
            },
        },
        InlineRun {
            text: " tail".into(),
            style,
        },
    ];
    let flat = flatten_runs(&runs, &theme, false);
    assert_eq!(flat.links, vec![(0..9, "https://x.dev".to_string())]);
}

#[gpui::test]
fn wide_blocks_scroll_sideways_only_on_sideways_gestures(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, ScrollDelta, ScrollHandle, ScrollWheelEvent, TouchPhase};

    struct Page(ScrollHandle);
    impl gpui::Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            div()
                .id("page")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.0)
                .child(
                    horizontal_scroller("wide-block".into())
                        .w(px(300.0))
                        .child(div().w(px(1200.0)).h(px(60.0))),
                )
                .child(div().h(px(2000.0)))
        }
    }
    let page = ScrollHandle::new();
    let window = cx.open_window(gpui::size(px(300.0), px(400.0)), {
        let page = page.clone();
        |_, _| Page(page)
    });
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear();
    });
    let block = scroller_handle(&"wide-block".into());
    // Near the block's top: it stays under the pointer after the page moves.
    let mut wheel = |dx: f32, dy: f32| {
        visual.simulate_event(ScrollWheelEvent {
            position: point(px(100.0), px(10.0)),
            delta: ScrollDelta::Pixels(point(px(dx), px(dy))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
        });
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
    };

    // A vertical swipe with trackpad drift moves the page, never the block.
    wheel(-3.0, -40.0);
    assert_eq!(block.offset().x, px(0.0));
    assert!(page.offset().y < px(0.0));
    // A sideways swipe moves the block and leaves the page where it was.
    let page_y = page.offset().y;
    wheel(-50.0, -4.0);
    assert!(block.offset().x < px(0.0));
    assert_eq!(page.offset().y, page_y);
    // A plain wheel tick is vertical even over a block that scrolls sideways.
    let block_x = block.offset().x;
    visual.simulate_event(ScrollWheelEvent {
        position: point(px(100.0), px(10.0)),
        delta: ScrollDelta::Lines(point(0.0, -1.0)),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
    });
    assert_eq!(block.offset().x, block_x);
}

#[test]
fn formulas_flatten_to_code_without_a_window_and_count_as_one_space() {
    let math = |tex: &str| InlineRun {
        text: tex.into(),
        style: InlineStyle {
            math: Some(MathKind::Inline),
            ..Default::default()
        },
    };
    let prose = |text: &str| InlineRun {
        text: text.into(),
        style: InlineStyle::default(),
    };
    let theme = Theme::dark();
    // No window to measure glue with: the source reads as inline code.
    let flat = flatten_runs(&[prose("so "), math("x^2")], &theme, false);
    assert_eq!(flat.text.as_ref(), format!("so {INLINE_CODE_MARGIN}x^2"));
    assert_eq!(flat.code_ranges.len(), 1);
    assert!(flat.math.is_empty());
    // Find counts a typeset formula as one glue space, and TeX that does
    // not typeset as the code it renders as.
    assert_eq!(runs_text(&[prose("a "), math("x")]), "a \u{a0}");
    assert_eq!(
        runs_text(&[prose("a "), math(r"\frac{x")]),
        format!("a {INLINE_CODE_MARGIN}\\frac{{x")
    );
}

#[test]
fn formulas_flatten_to_glue_with_a_math_env() {
    let theme = Theme::dark();
    let env = MathEnv {
        font_size: 14.0,
        glue: GlueWidths {
            nbsp: 3.9,
            narrow: 2.6,
        },
    };
    let runs = [
        InlineRun {
            text: "x ".into(),
            style: InlineStyle::default(),
        },
        InlineRun {
            text: r"\alpha^2".into(),
            style: InlineStyle {
                math: Some(MathKind::Inline),
                ..Default::default()
            },
        },
    ];
    let flat = flatten_runs_math(&runs, &theme, FontWeight::NORMAL, 14.0, Some(&env), false);
    let [span] = flat.math.as_slice() else {
        panic!("one formula");
    };
    assert_eq!(&flat.text[..2], "x ");
    assert_eq!(span.range.start, 2);
    assert_eq!(span.range.end, flat.text.len());
    assert!(
        flat.text[span.range.clone()]
            .chars()
            .all(|c| c == math::NBSP || c == math::NARROW_NBSP)
    );
    let ink = span.metrics.width * span.em_px;
    assert!(
        (span.glue_width - ink).abs() < 1.5,
        "{} vs {ink}",
        span.glue_width
    );
    assert_eq!(
        flat.runs.iter().map(|r| r.len).sum::<usize>(),
        flat.text.len()
    );
    let sources = flat.copy_sources.expect("formulas copy as source");
    assert_eq!(sources[0], (span.range.clone(), r"$\alpha^2$".to_string()));
}

#[test]
fn display_formulas_cut_a_paragraph_into_rows() {
    let run = |text: &str, math: Option<MathKind>| InlineRun {
        text: text.into(),
        style: InlineStyle {
            math,
            ..Default::default()
        },
    };
    let plain = [run("no display ", None), run("x", Some(MathKind::Inline))];
    assert!(paragraph_segments(&plain).is_none());
    let runs = [
        run("so ", None),
        run("x", Some(MathKind::Display)),
        run(" thus ", None),
        run("y", Some(MathKind::Display)),
    ];
    let segments = paragraph_segments(&runs).expect("has display math");
    let shape: Vec<String> = segments
        .iter()
        .map(|segment| match segment {
            Segment::Prose(runs) => format!("p:{}", runs_text(runs)),
            Segment::Display(tex) => format!("m:{tex}"),
        })
        .collect();
    assert_eq!(shape, ["p:so", "m:x", "p:thus", "m:y"]);
    // Find counts element by element, as the rows render.
    let block = Block::Paragraph {
        runs: runs.to_vec(),
    };
    assert_eq!(count_block_matches(&block, "s"), 2);
}

fn chip_runs() -> Vec<InlineRun> {
    vec![
        InlineRun {
            text: "see ".into(),
            style: InlineStyle::default(),
        },
        InlineRun {
            text: "crates/ui/src/markdown/render.rs:1126-1140".into(),
            style: InlineStyle {
                code: true,
                ..Default::default()
            },
        },
        InlineRun {
            text: ", then ".into(),
            style: InlineStyle::default(),
        },
        InlineRun {
            text: "apps/cypher/Cargo.toml".into(),
            style: InlineStyle {
                code: true,
                bold: true,
                ..Default::default()
            },
        },
    ]
}

/// The run covering byte `ix` of a flat text.
fn run_at(flat: &FlatText, ix: usize) -> &TextRun {
    let mut start = 0;
    flat.runs
        .iter()
        .find(|run| {
            start += run.len;
            ix < start
        })
        .unwrap()
}

#[test]
fn chips_set_the_name_in_medium_code_and_the_line_suffix_muted() {
    for theme in [Theme::light(), Theme::dark()] {
        let flat = flatten_runs_math(&chip_runs(), &theme, FontWeight::NORMAL, 14.0, None, true);
        assert_eq!(flat.refs.len(), 2);
        let chip = &flat.refs[0];
        let text = &flat.text[chip.range.clone()];
        let name_at = chip.range.start + text.find("render.rs").unwrap();
        let suffix_at = chip.range.start + text.find(":1126").unwrap();
        let name = run_at(&flat, name_at);
        assert_eq!(name.font.family, theme.font_mono);
        assert_eq!(name.font.weight, FontWeight::MEDIUM);
        assert_eq!(name.color, theme.text);
        assert_eq!(name.font_size, Some(px(14.0 * CODE_SCALE)));
        let suffix = run_at(&flat, suffix_at);
        assert_eq!(suffix.font.family, theme.font_mono);
        assert_eq!(suffix.font.weight, FontWeight::MEDIUM);
        assert_eq!(suffix.color, theme.text_muted);
        // The glue's last space and the tail are prose-font spaces.
        let sans_glue = chip.range.start + code_ref::ICON_GLUE_MONO.len();
        assert_eq!(run_at(&flat, sans_glue).font.family, theme.font_sans);
        assert_eq!(
            run_at(&flat, chip.range.end - 1).font.family,
            theme.font_sans
        );
        // A chip in bold text is semibold.
        let bold = run_at(&flat, flat.refs[1].range.start + code_ref::ICON_GLUE.len());
        assert_eq!(bold.font.weight, FontWeight::SEMIBOLD);
        // Find counts over the same text.
        assert_eq!(runs_text(&chip_runs()), flat.text.as_ref());
    }
}

#[test]
fn chip_weight_is_medium_semibold_in_bold_and_never_lighter_than_the_block() {
    assert_eq!(chip_weight(FontWeight::NORMAL, false), FontWeight::MEDIUM);
    assert_eq!(chip_weight(FontWeight::NORMAL, true), FontWeight::SEMIBOLD);
    assert_eq!(chip_weight(FontWeight::MEDIUM, true), FontWeight::SEMIBOLD);
    // A heading's own weight wins.
    assert_eq!(
        chip_weight(FontWeight::SEMIBOLD, false),
        FontWeight::SEMIBOLD
    );
    assert_eq!(chip_weight(FontWeight::BOLD, true), FontWeight::BOLD);
}

#[test]
fn chip_glue_and_tail_hold_no_line_break_opportunity() {
    // gpui's wrapper may break between two non-word characters; the
    // combining grapheme joiner (a word character) between the spaces
    // keeps a chip whole.
    assert_eq!(
        format!("{}{}", code_ref::ICON_GLUE_MONO, code_ref::ICON_GLUE_SANS),
        code_ref::ICON_GLUE
    );
    let is_word = |c: char| c.is_ascii_alphanumeric() || ('\u{300}'..='\u{36f}').contains(&c);
    for glue in [code_ref::ICON_GLUE, code_ref::CHIP_TAIL] {
        let chars: Vec<char> = glue.chars().collect();
        assert!(
            chars
                .windows(2)
                .all(|pair| is_word(pair[0]) || is_word(pair[1]))
        );
        assert!(chars.iter().all(|c| *c == '\u{a0}' || *c == '\u{34f}'));
    }
}

/// `(r, g, b, a)` of a colour in 0..=255.
fn rgba8(color: Hsla) -> (u8, u8, u8, u8) {
    let c = gpui::Rgba::from(color);
    let byte = |v: f32| (v * 255.0).round() as u8;
    (byte(c.r), byte(c.g), byte(c.b), byte(c.a))
}

#[test]
fn chip_style_is_neutral_ink_that_deepens_on_hover() {
    let light = Theme::light();
    let rest = ChipStyle::new(&light, 0.0);
    assert_eq!(rgba8(rest.wash), (0, 0, 0, 0x08));
    assert_eq!(rgba8(rest.hairline), (0, 0, 0, 0x14));
    let hover = ChipStyle::new(&light, 1.0);
    assert_eq!(rgba8(hover.wash), (0, 0, 0, 0x0f));
    assert_eq!(rgba8(hover.hairline), (0, 0, 0, 0x26));
    for style in [rest, hover] {
        assert_eq!(style.name, light.text);
        assert_eq!(style.glyph, light.text_muted);
        assert_eq!(style.suffix, light.text_muted);
    }

    let dark = Theme::dark();
    let rest = ChipStyle::new(&dark, 0.0);
    assert_eq!(rgba8(rest.wash), (255, 255, 255, 0x08));
    assert_eq!(rgba8(rest.hairline), (255, 255, 255, 0x14));
    let hover = ChipStyle::new(&dark, 1.0);
    assert_eq!(rgba8(hover.wash), (255, 255, 255, 0x0f));
    assert_eq!(rgba8(hover.hairline), (255, 255, 255, 0x26));
    assert_eq!(hover.name, dark.text);
    assert_eq!(hover.glyph, dark.text_muted);

    // Mid-fade sits between the two; progress outside 0..1 clamps.
    let mid = ChipStyle::new(&dark, 0.5);
    assert!((mid.wash.a - 0.045).abs() < 1e-6);
    assert!((mid.hairline.a - 0.115).abs() < 1e-6);
    assert_eq!(ChipStyle::new(&dark, 3.0), hover);
    assert_eq!(ChipStyle::new(&dark, -1.0), rest);
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<gpui::Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

#[test]
fn a_chip_on_one_line_is_one_box_padded_past_its_label() {
    let boxes = chip_boxes(&[rect(10.0, 2.0, 80.0, 18.0)], 2.0);
    assert_eq!(boxes, [rect(10.0, 2.0, 80.0 + CHIP_PAD_RIGHT, 18.0)]);
    // Rects on one line (a range gpui reports in pieces) merge.
    let boxes = chip_boxes(
        &[rect(10.0, 2.0, 30.0, 18.0), rect(40.0, 2.0, 50.0, 18.0)],
        2.0,
    );
    assert_eq!(boxes, [rect(10.0, 2.0, 80.0 + CHIP_PAD_RIGHT, 18.0)]);
    assert!(chip_boxes(&[], 2.0).is_empty());
}

#[test]
fn a_wrapped_chip_is_one_box_per_line_with_light_padding_at_the_break() {
    let boxes = chip_boxes(
        &[rect(300.0, 2.0, 40.0, 18.0), rect(0.0, 24.0, 30.0, 18.0)],
        2.0,
    );
    assert_eq!(
        boxes,
        [
            rect(300.0, 2.0, 40.0 + CHIP_PAD_WRAP, 18.0),
            rect(
                -CHIP_PAD_WRAP,
                24.0,
                30.0 + CHIP_PAD_WRAP + CHIP_PAD_RIGHT,
                18.0
            ),
        ]
    );
}

#[test]
fn chip_boxes_snap_to_device_pixels() {
    // 2x: edges land on half-px; 1x: on whole px.
    let lines = [rect(10.3, 2.2, 80.1, 17.6)];
    let [snapped] = chip_boxes(&lines, 2.0)[..] else {
        panic!("one box");
    };
    assert_eq!(snapped, rect(10.5, 2.0, 85.0, 18.0));
    let [snapped] = chip_boxes(&lines, 1.0)[..] else {
        panic!("one box");
    };
    assert_eq!(snapped, rect(10.0, 2.0, 85.0, 18.0));
}

/// A muted tree is one neutral tone: prose, bold, links, inline code and
/// fenced code all in the theme's secondary ink, even under a chat theme
/// that colours links and code; list markers in faint neutral ink, never the
/// accent. Its runs lay out exactly as the default tone's do, and the
/// default stays what every other surface draws.
#[test]
fn a_muted_tree_is_one_neutral_ink() {
    assert!(!RenderOptions::settled("default".into()).muted);
    let run = |text: &str, style: InlineStyle| InlineRun {
        text: text.into(),
        style,
    };
    let runs = [
        run("Plain ", InlineStyle::default()),
        run(
            "bold ",
            InlineStyle {
                bold: true,
                ..Default::default()
            },
        ),
        run(
            "link",
            InlineStyle {
                link: Some("https://example.com".into()),
                ..Default::default()
            },
        ),
        run(
            "code",
            InlineStyle {
                code: true,
                ..Default::default()
            },
        ),
    ];
    for mut theme in [Theme::light(), Theme::dark()] {
        theme.markdown_link = Some(gpui::rgb(0x3366ff).into());
        theme.inline_code_text = Some(gpui::rgb(0xffcc88).into());
        theme.inline_code_background = Some(gpui::rgb(0x332200).into());
        theme.code_block_text = Some(gpui::rgb(0x6655aa).into());
        theme.code_block_background = Some(gpui::rgb(0x112233).into());
        let muted = muted_theme(&theme);
        let flat = flatten_runs(&runs, &muted, false);
        for text_run in &flat.runs {
            assert_eq!(
                text_run.color, theme.text_muted,
                "every run in the secondary ink"
            );
        }
        let link = flat
            .runs
            .iter()
            .find_map(|r| r.underline)
            .expect("the link is underlined");
        assert_eq!(link.color, Some(theme.text_muted));
        // Washes and fences fall back to the neutral defaults.
        assert_eq!(inline_code_wash(&muted).s, 0.0, "no hue behind inline code");
        assert_ne!(
            code_block_background(&muted),
            theme.code_block_background.unwrap()
        );
        assert_eq!(code_block_theme(&muted).text, theme.text_muted);
        // Markers: faint and neutral muted, the accent otherwise.
        assert_eq!(list_marker_color(&theme, true), theme.text_faint);
        assert_eq!(list_marker_color(&theme, false), theme.accent.opacity(0.85));
        // Same text, same fonts, same lengths: only the colours differ.
        let plain = flatten_runs(&runs, &theme, false);
        assert_eq!(plain.text, flat.text);
        assert_eq!(plain.code_ranges, flat.code_ranges);
        let shape = |f: &FlatText| {
            f.runs
                .iter()
                .map(|r| (r.len, r.font.clone(), r.font_size))
                .collect::<Vec<_>>()
        };
        assert_eq!(shape(&plain), shape(&flat));
        assert_ne!(
            plain.runs[2].color, flat.runs[2].color,
            "the link loses its colour"
        );
    }
}
