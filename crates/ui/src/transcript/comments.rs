//! Transcript comments (shared CommentPopup).

use super::*;

impl Transcript {
    /// Selection lifecycle callbacks for one row's text elements: a settle
    /// shows the shared [`crate::comment_popup::CommentPopup`] pill at the
    /// selection endpoint, a new drag or a clear hides it. Built per-row
    /// (each row's elements carry their own key) but target the transcript
    /// entity as a whole.
    pub(super) fn selection_ui_for(
        &self,
        _row_id: &SharedString,
        cx: &mut Context<Self>,
    ) -> markdown::render::SelectionUi {
        let popup = self.comment_popup.clone();
        let entity = cx.weak_entity();
        // Copied: the scope rides the 'static callbacks (Copy), so the
        // closures never borrow `self`.
        let scope = self.scope;
        // A fresh drag start closes ANY surface's pill — only one floating UI
        // may exist — without touching the just-begun selection. A cleared
        // selection hides only the TRANSCRIPT pill (scoped dismissal).
        let dismiss_popup = popup.clone();
        let started: crate::markdown::render::WindowHandler = Rc::new(move |_window, cx| {
            if let Some(popup) = dismiss_popup.upgrade() {
                popup.update(cx, |popup, cx| {
                    popup.selection_started(crate::comment_popup::CommentOwner::Markdown(scope), cx)
                });
            }
        });
        let clear_popup = popup.clone();
        let cleared: crate::markdown::render::WindowHandler = Rc::new(move |_window, cx| {
            if let Some(popup) = clear_popup.upgrade() {
                popup.update(cx, |popup, cx| {
                    popup.dismiss_if_owner(crate::comment_popup::CommentOwner::Markdown(scope), cx)
                });
            }
        });
        let settled: crate::markdown::render::SelectionSettledHandler = {
            let popup = popup.clone();
            Rc::new(move |snapshot, anchor, _window, cx| {
                // Capture the selected chat at SETTLE time — the saved
                // comment routes to the chat the quote came from even if a
                // switch happens before Save.
                let Some(chat_id) = entity
                    .update(cx, |this: &mut Transcript, _| this.chat_id.clone())
                    .ok()
                    .flatten()
                else {
                    return;
                };
                // Hands the shared popup the quote + head (it keeps the pill
                // attached to the text and clears the transcript wash on
                // save/cancel).
                let clear = {
                    let entity = entity.clone();
                    Rc::new(move |cx: &mut gpui::App| {
                        crate::markdown::selection::clear(scope);
                        entity.update(cx, |_, cx| cx.notify()).ok();
                    })
                };
                // Side Chat source: the message whose text the
                // selection settles in — resolved from the head row (the row
                // ids encode the entry; a row a doc commit replaced falls
                // back to `None`, and the engine then labels the context
                // from the transcript tail).
                let anchor_message_id = entity
                    .update(cx, |this: &mut Transcript, _| {
                        this.entry_for_row(snapshot.head_row())
                    })
                    .ok()
                    .flatten();
                // A quote taken from a displayed translation maps back to the
                // agent's own words now, against the transcript the selected
                // rows were built from — by save time a commit may have moved
                // on.
                let origin = entity
                    .update(cx, |this: &mut Transcript, cx| {
                        crate::quote_origin::agent_quote(
                            &this.state.read(cx).transcript,
                            &snapshot.spans,
                        )
                    })
                    .ok()
                    .flatten();
                if let Some(popup) = popup.upgrade() {
                    popup.update(cx, |popup, cx| {
                        popup.offer(
                            chat_id,
                            snapshot.text.clone(),
                            origin,
                            anchor,
                            crate::comment_popup::CommentOwner::Markdown(scope),
                            Some(crate::comment_popup::CommentHead {
                                key: snapshot.head_key.clone(),
                                ix: snapshot.head_ix,
                                scope,
                            }),
                            clear,
                            Some(cypher_proto::SideChatSource::Transcript { anchor_message_id }),
                            cx,
                        );
                    });
                }
            })
        };
        markdown::render::SelectionUi {
            on_started: started,
            on_cleared: cleared,
            on_settled: settled,
        }
    }

    /// Hide the shared floating affordance when it belongs to the transcript
    /// (never another surface's pill; never clears the selection that was
    /// just begun).
    fn dismiss_comment_ui(&mut self, cx: &mut Context<Self>) {
        if let Some(popup) = self.comment_popup.upgrade() {
            popup.update(cx, |popup, cx| {
                popup.dismiss_if_owner(crate::comment_popup::CommentOwner::Markdown(self.scope), cx)
            });
        }
    }

    /// Close the floating affordance and remove the transcript selection wash.
    /// Also shell-driven: a tile's tab closing or going to the background
    /// takes its transcript's comment pill/editor and selection with it.
    pub fn dismiss_comment_ui_and_selection(&mut self, cx: &mut Context<Self>) {
        self.dismiss_comment_ui(cx);
        crate::markdown::selection::clear(self.scope);
    }

    /// Whether `row_id` is still a live row — the offer's head row; false
    /// means it was replaced by a doc commit.
    fn row_live(&self, row_id: &str) -> bool {
        self.rows.iter().any(|r| r.id.as_ref() == row_id)
    }

    /// The message entry a row belongs to (Side Chat anchor): rows
    /// encode their entry in `Row::entry_id`, but only the transcript can
    /// resolve a row id to it. `None` when the row is gone (replaced by a
    /// doc commit).
    fn entry_for_row(&self, row_id: &str) -> Option<String> {
        self.rows
            .iter()
            .find(|r| r.id.as_ref() == row_id)
            .map(|r| r.entry_id.to_string())
    }

    /// The shared popup's TRANSCRIPT offer anchors to a row a doc commit
    /// replaced — dismiss it and the stale selection wash. Scope-checked so
    /// a diff pane's offer (whose row id never matches a transcript row) is
    /// never touched. Runs from render so a streaming splice is caught the
    /// same frame it lands.
    pub(super) fn dismiss_stale_popup(&mut self, cx: &mut Context<Self>) {
        let Some(popup) = self.comment_popup.upgrade() else {
            return;
        };
        // The head may come from the OFFER or the open EDITOR — a doc commit
        // replacing the row invalidates both (the editor's quote would stale
        // under the selection).
        let stale = popup.read(cx).head().is_some_and(|head| {
            head.scope == self.scope
                && !self.row_live(crate::markdown::selection::row_of_key(&head.key))
        });
        if stale {
            // Runs from RENDER while the transcript is mid-render: defer so
            // the popup's dismiss_and_clear (which notifies the transcript
            // via its clear-selection closure) can't re-enter self mid-frame.
            let popup = popup.clone();
            cx.defer(move |cx| {
                popup.update(cx, |popup, cx| popup.dismiss_and_clear(cx));
            });
        }
    }

    /// Request highlights for the code blocks of a tree. `only` limits to one
    /// block index (split rows); `None` covers the whole tree (live rows).
    fn code_highlight_for(
        &mut self,
        row_id: &SharedString,
        tree: &Arc<BlockTree>,
        only: Option<usize>,
        cx: &mut Context<Self>,
    ) -> HashMap<usize, Option<Arc<cypher_syntax::HighlightedDocument>>> {
        let mut out = HashMap::new();
        for (ix, top) in tree.blocks.iter().enumerate() {
            if only.is_some_and(|o| o != ix) {
                continue;
            }
            if let Block::CodeBlock { language, code, .. } = &top.block
                && let Some((lang, source)) =
                    crate::markdown::diff_fence::highlight_input(language.as_deref(), code)
            {
                out.insert(
                    ix,
                    self.highlights
                        .request(row_id.clone(), ix, lang, &source, cx),
                );
            }
        }
        out
    }

    fn tool_diff_highlight_for(
        &mut self,
        row_id: &SharedString,
        tool_ix: usize,
        detail: &ToolDetail,
        cx: &mut Context<Self>,
    ) -> Option<Arc<crate::changes::DiffHighlights>> {
        let ToolDetail::Diff {
            file,
            old_text,
            new_text,
        } = detail
        else {
            return None;
        };
        let cache_row: SharedString = format!("{row_id}#tool-diff-{tool_ix}").into();
        let old = match old_text {
            Some(source) => {
                let path = file.old_path.as_deref().unwrap_or(&file.path);
                let lang = cypher_syntax::language_for_path(path)?;
                Some(
                    self.highlights
                        .request(cache_row.clone(), 0, lang, source, cx)?,
                )
            }
            None => None,
        };
        let new = match new_text {
            Some(source) => {
                let lang = cypher_syntax::language_for_path(&file.path)?;
                Some(self.highlights.request(cache_row, 1, lang, source, cx)?)
            }
            None => None,
        };
        Some(Arc::new(crate::changes::DiffHighlights { old, new }))
    }

    /// One top-level markdown block row: settled, or `live` under the
    /// streaming fade veil.
    pub(super) fn render_markdown_block(
        &mut self,
        row_id: &SharedString,
        block: MarkdownBlockRow<'_>,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let MarkdownBlockRow {
            tree,
            block_ix,
            live,
        } = block;
        // Per-appended-chunk fade veil (opacity only — layout commits
        // instantly). Reduced motion renders with no veil at all.
        // Baseline rows (text already streamed when the transcript
        // attached) start seeded: the existing reply must not fade in
        // on a session switch — only fresh appends animate.
        let veil = (live && !motion::reduced_motion(cx)).then(|| {
            self.veils
                .entry(row_id.clone())
                .or_insert_with(|| {
                    if self.veil_baseline.contains(row_id) {
                        Rc::new(RefCell::new(RowVeil::seeded()))
                    } else {
                        Rc::default()
                    }
                })
                .clone()
        });
        let opts = RenderOptions {
            row_key: row_id.clone(),
            veil: veil.clone(),
            cache: Some(self.render_cache.clone()),
            now: Instant::now(),
            copy: Some(self.copy_ui_for(row_id, cx)),
            selection: Some(self.selection_ui_for(row_id, cx)),
            scope: self.scope,
            link: self.link_handler.clone(),
            diagram_toggled: Some(self.diagram_toggled_for(row_id, cx)),
            code_refs: Some(self.code_ref_ui(cx)),
            git_refs: self.git_ref_ui(cx),
            artifact: self.artifact_handler.clone(),
            artifact_patches: Some({
                let index = self.artifacts.clone();
                Rc::new(move |row: &str, code: &str| index.borrow().patch_outcome(row, code))
            }),
            images: Some(self.image_ui(cx)),
            file_previews: Some(self.file_preview_ui(cx)),
            live,
            justify: false,
            muted: false,
        };
        let highlight = self.code_highlight_for(row_id, tree, Some(block_ix), cx);
        let Some(top) = tree.blocks.get(block_ix) else {
            return gpui::Empty.into_any_element();
        };
        // A landing diagram is taller than the source it replaces: remeasure
        // its row, keeping the scroll anchor.
        let diagram_row = row_id.clone();
        let streaming_tail = live && block_ix + 1 == tree.blocks.len();
        self.request_images(&top.block, row_id, streaming_tail, cx);
        self.request_file_previews(
            &top.block,
            row_id,
            streaming_tail,
            window.scale_factor(),
            cx,
        );
        markdown::mermaid::request_block(
            &top.block,
            theme,
            window.scale_factor(),
            cx,
            move |this: &mut Self, cx| this.remeasure_row(&diagram_row, cx),
        );
        let el = markdown::render::render_block(
            &top.block,
            markdown::render::BlockCtx::top(block_ix, &opts, theme),
            window,
            highlight
                .get(&block_ix)
                .and_then(|o| o.as_deref())
                .map(|document| document.lines.as_slice()),
        );
        // The attach pass for this row is done (every element rendered
        // above seeded its baseline synchronously): elements appearing
        // from the NEXT pass on are newly streamed and fade normally.
        if let Some(veil) = &veil {
            veil.borrow_mut().finish_seeding();
        }
        // Drive the veil clock: while any chunk is still dissolving,
        // repaint next frame (self-limiting — one callback per frame).
        if veil.is_some_and(|v| v.borrow().is_fading()) {
            let id = cx.entity_id();
            window.on_next_frame(move |_, cx| cx.notify(id));
        }
        el
    }

    /// Remeasure one row whose height changed in place (a diagram landed or
    /// switched to its source), keeping the scroll anchor.
    pub(super) fn remeasure_row(&mut self, row_id: &SharedString, cx: &mut Context<Self>) {
        if let Some(ix) = self.rows.iter().position(|row| &row.id == row_id) {
            self.list.remeasure_items(ix..ix + 1);
        }
        cx.notify();
    }

    fn diagram_toggled_for(
        &self,
        row_id: &SharedString,
        cx: &mut Context<Self>,
    ) -> markdown::render::WindowHandler {
        let row_id = row_id.clone();
        let entity = cx.weak_entity();
        Rc::new(move |_window, cx| {
            entity
                .update(cx, |this, cx| this.remeasure_row(&row_id, cx))
                .ok();
        })
    }

    /// The compact icon-based toggle over a mixed work run ([`RowKind::Activity`]):
    /// a chevron tile and a single-line `[icon] count` strip with hover tooltips.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_activity_toggle(
        &self,
        row_id: &SharedString,
        open: bool,
        summary: SharedString,
        items: &[cypher_proto::view::SummaryItem],
        column_width: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = row_id.clone();
        div()
            .w_full()
            .flex()
            .child(
                summary_header(row_id, "toggle", open, summary, items, column_width, theme)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_pins.insert(key.clone(), !open);
                        // A local fold change: rebuild despite an unchanged
                        // state revision.
                        this.synced_revision = None;
                        this.sync(cx);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    /// Compact frameless-capsule toggle over a standalone reasoning part
    /// ([`RowKind::Thought`], `nested == false`): matches [`summary_header`]
    /// with a single lightbulb capsule (and a running spinner arc while
    /// streaming) while preserving `"Thought"` / `"Thinking…"` hover tooltips.
    /// Clicking pins the other state and rebuilds the rows, which shows or
    /// hides the thought blocks below it.
    pub(super) fn render_thought_toggle(
        &self,
        row_id: &SharedString,
        open: bool,
        live: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = row_id.clone();
        let group_name: SharedString = format!("{row_id}-thought-grp").into();
        let label: SharedString = if live { "Thinking…" } else { "Thought" }.into();
        let pill_tip = label.clone();
        let chev_tip = label;
        let pill_bg = theme.text.opacity(SUMMARY_PILL_BG_ALPHA);
        let pill_hover_bg = theme.text.opacity(SUMMARY_PILL_HOVER_BG_ALPHA);
        let icon_color = theme.text_muted.opacity(0.85);
        let hover_color = theme.text;
        let pad_x = if live {
            SUMMARY_PILL_PX_WITH_COUNT
        } else {
            SUMMARY_PILL_PX_ICON_ONLY
        };
        let mut pill = div()
            .id(SharedString::from(format!("{row_id}-thought-pill")))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(SUMMARY_PAIR_GAP))
            .h(px(SUMMARY_PILL_HEIGHT))
            .px(px(pad_x))
            .rounded(px(SUMMARY_PILL_RADIUS))
            .bg(pill_bg)
            .group_hover(group_name.clone(), move |s| s.bg(pill_hover_bg))
            .child(
                crate::kit::icons::icon(summary_icon_path(cypher_proto::view::thought_icon_id()))
                    .size(px(SUMMARY_ICON_SIZE))
                    .text_color(icon_color)
                    .group_hover(group_name.clone(), move |s| s.text_color(hover_color)),
            )
            .tooltip(move |_, cx| {
                cx.new(|_| MessageActionTooltip {
                    text: pill_tip.clone(),
                })
                .into()
            })
            .tooltip_show_delay(Duration::from_millis(350));
        if live {
            pill = pill.child(crate::kit::loaders::status_arc(
                theme.text_muted,
                12.0,
                cx.entity_id(),
            ));
        }

        let chev_hover = theme.text;
        div()
            .w_full()
            .flex()
            .child(
                div()
                    .id(SharedString::from(format!("{row_id}-toggle")))
                    .group(group_name.clone())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .pr(px(4.0))
                    .h(px(26.0))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_pins.insert(key.clone(), !open);
                        // A local fold change: rebuild despite an unchanged
                        // state revision.
                        this.synced_revision = None;
                        this.sync(cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .id(SharedString::from(format!("{row_id}-chev")))
                            .flex_none()
                            .child(
                                fold_chevron(open, theme.text_muted.opacity(0.7))
                                    .group_hover(group_name, move |s| s.text_color(chev_hover)),
                            )
                            .tooltip(move |_, cx| {
                                cx.new(|_| MessageActionTooltip {
                                    text: chev_tip.clone(),
                                })
                                .into()
                            })
                            .tooltip_show_delay(Duration::from_millis(350)),
                    )
                    .child(pill),
            )
            .into_any_element()
    }

    /// A thought inside a work run: a frameless narrative beat anchored to a
    /// hollow node on the run's timeline rail, displaying the thought's first
    /// line directly. Clicking shows or hides its text below.
    pub(super) fn render_thought_chip(
        &self,
        row_id: &SharedString,
        open: bool,
        live: bool,
        preview: SharedString,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = row_id.clone();
        let group_name: SharedString = format!("{row_id}-thought-grp").into();
        let hover_bg = theme.text.opacity(TIMELINE_ROW_HOVER_ALPHA);
        let label = if preview.trim().is_empty() {
            SharedString::from(if live { "Thinking…" } else { "Thought" })
        } else {
            preview
        };
        let chev = div()
            .size(px(16.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(10.0))
            .text_color(theme.text_muted)
            .child(SharedString::from(if open { "▾" } else { "▸" }));
        let chev = if open {
            chev.opacity(0.8)
        } else {
            chev.opacity(0.0)
                .group_hover(group_name.clone(), |s| s.opacity(0.8))
        };
        div()
            .h(px(THOUGHT_ROW_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .child(timeline_gutter(Some(TimelineNode::Thought), theme).h_full())
            .child(
                div()
                    .id(SharedString::from(format!("{row_id}-toggle")))
                    .group(group_name)
                    .ml(px(6.0))
                    .mt(px(THOUGHT_TOP_PAD))
                    .mb(px(1.0))
                    .h(px(THOUGHT_CARD_HEIGHT))
                    .min_w_0()
                    .flex_1()
                    .overflow_hidden()
                    .rounded(px(6.0))
                    .px(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_pins.insert(key.clone(), !open);
                        // A local fold change: rebuild despite an unchanged
                        // state revision.
                        this.synced_revision = None;
                        this.sync(cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(if open {
                                gpui::FontWeight::MEDIUM
                            } else {
                                gpui::FontWeight::NORMAL
                            })
                            .text_color(if open {
                                theme.text
                            } else {
                                theme.text.opacity(0.86)
                            })
                            .child(label),
                    )
                    .when(live, |row| {
                        row.children(tool_status_icon(ToolStatus::Running, theme, cx.entity_id()))
                    })
                    .child(chev),
            )
            .into_any_element()
    }

    /// The row a capped work run folds its start behind, on the run's timeline
    /// rail like the group's own overflow row. A click reveals the run whole,
    /// or caps it again.
    pub(super) fn render_run_overflow(
        &self,
        row_id: &SharedString,
        run: &SharedString,
        tools: usize,
        thoughts: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = run.clone();
        let hover_bg = theme.text.opacity(TIMELINE_ROW_HOVER_ALPHA);
        let hover_color = theme.text_muted;
        div()
            .h(px(OVERFLOW_ROW_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .child(timeline_gutter(None, theme).h_full())
            .child(
                div()
                    .id(SharedString::from(format!("{row_id}-toggle")))
                    .ml(px(6.0))
                    .h(px(24.0))
                    .min_w_0()
                    .flex_1()
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(theme.text_faint)
                    .hover(move |s| s.bg(hover_bg).text_color(hover_color))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.tool_overflow.remove(&key) {
                            this.tool_overflow.insert(key.clone());
                        }
                        // The cap is applied when rows are built: rebuild despite an
                        // unchanged state revision.
                        this.synced_revision = None;
                        this.sync(cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme.text_faint.opacity(0.75))
                            .child("···"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .child(SharedString::from(run_overflow_label(tools, thoughts))),
                    ),
            )
            .into_any_element()
    }

    /// A tool group's header and chips. A `nested` group belongs to a work
    /// run: the run's toggle is its header, so it shows only its chips, less
    /// the `skip` leading ones its run's cap folds away.
    pub(super) fn render_tool_group(
        &mut self,
        row_id: &SharedString,
        group: ToolGroupRow<'_>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ToolGroupRow {
            tools,
            auto_open,
            nested,
            skip,
            column_width,
        } = group;
        let fold = self.folds.get(row_id).copied().unwrap_or_default();
        let open = nested || fold.open.unwrap_or(auto_open);
        // Under a header the chips start just below it; in a run, the row's
        // own gap places them.
        let chips_top_pad = if nested { 0.0 } else { CHIPS_TOP_PAD };
        // Cap: an open group renders its LAST `limit` chips, with the older
        // ones behind one "Show N earlier tool calls" row. A long agent run
        // then costs a bounded slice of the transcript instead of pushing the
        // answer off-screen. Revealing is per row and survives re-renders.
        // A work run caps its calls as a whole, under its own overflow row
        // ([`cap_work_runs`]).
        let (hidden, overflow_row) = if nested {
            (skip, false)
        } else {
            let revealed = self.tool_overflow.contains(row_id);
            let limit = crate::appearance::chat_style::settings(cx).tool_call_limit;
            let hidden = hidden_tool_count(tools.len(), limit, revealed);
            // The row stays after revealing (as "Show fewer") so the same
            // click target puts the chips back.
            let overflow_row =
                hidden > 0 || (revealed && hidden_tool_count(tools.len(), limit, false) > 0);
            (hidden, overflow_row)
        };
        let paints = self.chip_paints(row_id, tools, hidden, cx);
        let open_height = chips_height(tools.len() - hidden) - (CHIPS_TOP_PAD - chips_top_pad)
            + if overflow_row {
                OVERFLOW_ROW_HEIGHT
            } else {
                0.0
            }
            + paints
                .iter()
                .enumerate()
                .filter(|(ix, paint)| paint.open && *ix >= hidden)
                .map(|(_, paint)| {
                    paint.invocation.as_deref().map_or(0.0, detail_height)
                        + paint.detail.as_deref().map_or(0.0, |detail| {
                            chip_detail_height(detail, paint.screenshot_ready)
                        })
                        + if paint.affordance.is_some() {
                            BLOB_AFFORDANCE_HEIGHT
                        } else {
                            0.0
                        }
                })
                .sum::<f32>();
        let target = if open { open_height } else { 0.0 };
        let summary = SharedString::from(tool_group_summary(tools));
        let items = tool_group_summary_items(tools);
        let frame = ToolGroupFrame {
            row_id,
            open_height,
            theme,
        };

        let header = tool_group_header(&frame, open, auto_open, summary, &items, column_width, cx);
        let overflow = overflow_row.then(|| tool_overflow_row(&frame, hidden, cx));
        let chips = div()
            .pt(px(chips_top_pad))
            .flex()
            .flex_col()
            .gap(px(CHIP_GAP))
            .children(overflow)
            .children(
                tools
                    .iter()
                    .zip(paints)
                    .enumerate()
                    .skip(hidden)
                    .map(|(ix, (tool, paint))| self.render_tool_chip(&frame, ix, tool, paint, cx)),
            );

        // Fold body: 200ms committed-height tween on a USER toggle only — and
        // only within a short window of the click. Auto-open (streaming) and
        // content growth never tween, and a SETTLED fold renders at its static
        // height: leaving the tween armed replayed it on every remount, which
        // in a virtualized list means every scroll-back-into-view (only `open`
        // toggles animate — composes with the stick spring).
        let animating = !motion::reduced_motion(cx)
            && fold.epoch > 0
            && fold
                .toggled_at
                .is_some_and(|at| at.elapsed() < FOLD_TWEEN_WINDOW);
        let body: AnyElement = if animating {
            let from = fold.from;
            div()
                .overflow_hidden()
                .child(chips)
                .with_animation(
                    SharedString::from(format!("{row_id}-fold{}", fold.epoch)),
                    RESIZE.animation(),
                    move |el, t| el.h(px(motion::lerp(from, target, t))),
                )
                .into_any_element()
        } else {
            div()
                .overflow_hidden()
                .h(px(target))
                .child(chips)
                .into_any_element()
        };
        if nested {
            return body;
        }

        div()
            .flex()
            .flex_col()
            .child(div().w_full().flex().child(header))
            .child(body)
            .into_any_element()
    }

    /// What each chip paints this frame: its effective detail and
    /// invocation, fetch affordance, fold state and diff highlights.
    fn chip_paints(
        &mut self,
        row_id: &SharedString,
        tools: &[ToolItem],
        hidden: usize,
        cx: &mut Context<Self>,
    ) -> Vec<ChipPaint> {
        // Chips render their EFFECTIVE detail: the precomputed doc-resident
        // one, upgraded in place by a fetched sidecar blob (chat2-sync A3).
        // Resolved per paint (a HashMap probe per chip) so fetched content
        // needs no row rebuild — arrival is a cx.notify, like a fold toggle.
        let details: Vec<Option<Arc<ToolDetail>>> = tools
            .iter()
            .map(|tool| self.effective_detail(tool))
            .collect();
        // Full-invocation blocks — with them, a chip expands even without
        // output: the click answers "what exactly was this call?" (a call
        // whose header already shows all of it has none).
        let invocations: Vec<Option<Arc<ToolDetail>>> =
            tools.iter().map(|tool| tool.invocation.clone()).collect();
        let affordances: Vec<Option<(SharedString, SharedString)>> = tools
            .iter()
            .map(|tool| self.blob_affordance(tool))
            .collect();
        // Which chips have their detail block open (render-local, analytic —
        // the FINAL state; a mid-tween detail already counts as its target).
        let detail_folds: Vec<FoldState> = details
            .iter()
            .zip(&invocations)
            .enumerate()
            .map(|(ix, (detail, invocation))| {
                if detail.is_none() && invocation.is_none() {
                    return FoldState::default();
                }
                self.tool_details
                    .get(&SharedString::from(format!("{row_id}#d{ix}")))
                    .copied()
                    .unwrap_or_default()
            })
            .collect();
        let detail_opens: Vec<bool> = details
            .iter()
            .zip(&invocations)
            .zip(&detail_folds)
            .map(|((detail, invocation), fold)| {
                (detail.is_some() || invocation.is_some()) && fold.open.unwrap_or(false)
            })
            .collect();
        // Queue local-only desktop_screenshot / desktop_run preview loads for
        // visible chips so analytic heights (`screenshot_ready`) match the
        // rendered body.
        let screenshot_ready: Vec<bool> = tools
            .iter()
            .zip(&details)
            .enumerate()
            .map(|(ix, (tool, detail))| {
                if ix < hidden
                    || !tool.resolved
                    || (tool.is_error
                        && cypher_proto::view::desktop_tool_kind(&tool.call)
                            != Some(cypher_proto::view::DesktopToolKind::Run))
                {
                    return false;
                }
                let Some(ToolDetail::DesktopScreenshot {
                    screenshot_path: Some(path),
                    ..
                }) = detail.as_deref()
                else {
                    return false;
                };
                let (_, shown) = self.request_desktop_screenshot(path, row_id, cx);
                matches!(shown, crate::markdown::image::Shown::Ready(_))
            })
            .collect();
        // Hidden chips are not rendered, so their diffs are not tokenized.
        let detail_highlights: Vec<Option<Arc<crate::changes::DiffHighlights>>> = details
            .iter()
            .enumerate()
            .map(|(ix, detail)| {
                detail
                    .as_deref()
                    .filter(|_| detail_opens[ix] && ix >= hidden)
                    .and_then(|detail| self.tool_diff_highlight_for(row_id, ix, detail, cx))
            })
            .collect();
        details
            .into_iter()
            .zip(invocations)
            .zip(affordances)
            .zip(detail_folds)
            .zip(detail_opens)
            .zip(detail_highlights)
            .zip(screenshot_ready)
            .map(
                |(
                    (((((detail, invocation), affordance), fold), open), highlight),
                    screenshot_ready,
                )| ChipPaint {
                    detail,
                    invocation,
                    affordance,
                    fold,
                    open,
                    highlight,
                    screenshot_ready,
                },
            )
            .collect()
    }

    /// The tool's detail as shown: among fetched blobs, the most recently
    /// REQUESTED one wins — a tool can carry both a diff and an output ref,
    /// and the user's last click decides which upgrade is showing.
    fn effective_detail(&self, tool: &ToolItem) -> Option<Arc<ToolDetail>> {
        let mut best: Option<(u64, Arc<ToolDetail>)> = None;
        for blob_ref in [&tool.diff_ref, &tool.output_ref].into_iter().flatten() {
            if let Some(BlobFetch::Ready(detail)) = self.blob_details.get(blob_ref) {
                let order = self.blob_fetch_order.get(blob_ref).copied().unwrap_or(0);
                if best.as_ref().is_none_or(|(o, _)| order > *o) {
                    best = Some((order, detail.clone()));
                }
            }
        }
        best.map(|(_, d)| d).or_else(|| tool.detail.clone())
    }

    /// Fetch affordance under an open detail whose full payload is still
    /// sidecar-only: `(ref, label)`. Diff offered first (the richer
    /// upgrade), then the output — a fetched ref hands the affordance to
    /// the NEXT unfetched one instead of retiring it (both must stay
    /// reachable when a tool has both).
    fn blob_affordance(&self, tool: &ToolItem) -> Option<(SharedString, SharedString)> {
        // The currently-displayed ref (same recency rule as
        // `effective_detail`): its affordance is spent; any OTHER
        // Ready ref stays offered as a no-fetch toggle.
        let shown: Option<&SharedString> = {
            let mut best: Option<(u64, &SharedString)> = None;
            for blob_ref in [&tool.diff_ref, &tool.output_ref].into_iter().flatten() {
                if matches!(self.blob_details.get(blob_ref), Some(BlobFetch::Ready(_))) {
                    let order = self.blob_fetch_order.get(blob_ref).copied().unwrap_or(0);
                    if best.is_none_or(|(o, _)| order > o) {
                        best = Some((order, blob_ref));
                    }
                }
            }
            best.map(|(_, r)| r)
        };
        let candidates = [
            (tool.diff_ref.as_ref(), "diff", None),
            (tool.output_ref.as_ref(), "output", tool.output_bytes),
        ];
        for (blob_ref, what, bytes) in candidates {
            let Some(blob_ref) = blob_ref else { continue };
            let label = match self.blob_details.get(blob_ref) {
                Some(BlobFetch::Ready(_)) => {
                    if shown == Some(blob_ref) {
                        continue;
                    }
                    format!("Show full {what}")
                }
                Some(BlobFetch::Loading(_)) => format!("Loading full {what}…"),
                Some(BlobFetch::Failed) => {
                    format!("Couldn't load full {what} — tap to retry")
                }
                None => match bytes {
                    Some(b) => format!("Show full {what} ({})", format_kb(b)),
                    None => format!("Show full {what}"),
                },
            };
            return Some((blob_ref.clone(), SharedString::from(label)));
        }
        None
    }

    /// One chip of a tool group: a bare chip, or — with a detail or an
    /// invocation to show — an expandable card on the guide rail.
    fn render_tool_chip(
        &self,
        frame: &ToolGroupFrame<'_>,
        ix: usize,
        tool: &ToolItem,
        paint: ChipPaint,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ToolGroupFrame {
            row_id,
            open_height,
            theme,
        } = *frame;
        let detail = paint.detail;
        let invocation = paint.invocation;
        let key = SharedString::from(format!("{row_id}#d{ix}"));
        let badge_id = SharedString::from(format!("{key}-perm"));
        let thumb = self.tool_thumbnail(tool, row_id, &key, cx);
        if detail.is_none() && invocation.is_none() {
            return tool_chip(tool, badge_id, thumb, theme, cx.entity_id());
        }
        let affordance = paint.affordance;
        let affordance_h = if affordance.is_some() {
            BLOB_AFFORDANCE_HEIGHT
        } else {
            0.0
        };
        let open = paint.open;
        let dfold = paint.fold;
        // Expandable tool row: transparent at rest, gaining a quiet frameless
        // surface only when expanded (failures stay transparent at rest and
        // signal via red text/icon ink). The timeline gutter stretches with
        // the row, so an open detail never breaks the vertical rail.
        //
        // The card's height is EXPLICIT, matching the group's analytic height
        // and driving the open/close tween.
        let closed_h = CHIP_CARD_HEIGHT;
        let open_h = CHIP_CARD_HEIGHT
            + invocation.as_deref().map_or(0.0, detail_height)
            + detail
                .as_deref()
                .map_or(0.0, |d| chip_detail_height(d, paint.screenshot_ready))
            + affordance_h;
        let card_target = if open { open_h } else { closed_h };
        let animating = !motion::reduced_motion(cx)
            && dfold.epoch > 0
            && dfold
                .toggled_at
                .is_some_and(|at| at.elapsed() < FOLD_TWEEN_WINDOW);
        let surface_open = open || animating;
        let running = ToolStatus::of(tool) == ToolStatus::Running;
        let toggle_key = key.clone();
        let group_key = row_id.clone();
        let hover_group = SharedString::from(format!("{key}-grp"));
        let header_hover_bg = theme.text.opacity(TIMELINE_ROW_HOVER_ALPHA);
        let mut card = div()
            .my(px((CHIP_HEIGHT - CHIP_CARD_HEIGHT) / 2.0))
            .ml(px(10.0))
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(if surface_open { 8.0 } else { 7.0 }));
        if surface_open {
            card = card.bg(theme.text.opacity(TOOL_OPEN_SURFACE_ALPHA));
        }
        card = card.child(
            div()
                .id(key.clone())
                .debug_selector({
                    let selector = key.clone();
                    move || selector.to_string()
                })
                .group(hover_group.clone())
                .cursor_pointer()
                .hover(move |s| s.bg(header_hover_bg))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let entry = this.tool_details.entry(toggle_key.clone()).or_default();
                    let currently_open = entry.open.unwrap_or(false);
                    entry.from = if currently_open { open_h } else { closed_h };
                    entry.open = Some(!currently_open);
                    entry.epoch += 1;
                    entry.toggled_at = Some(Instant::now());
                    // Arm the GROUP body's height tween too (open
                    // state untouched): the body's height is
                    // analytic over the final detail state, so
                    // without a tween the row snaps to the target
                    // height while the card is still mid-tween —
                    // content below teleported on expand and the
                    // shrinking card clipped on collapse (user
                    // report). `open_height` was computed with
                    // the detail still in its pre-click state,
                    // which is exactly the tween's start; both
                    // tweens share the click instant and the
                    // RESIZE curve, so the row tracks the card's
                    // bottom edge frame-for-frame.
                    let group = this.folds.entry(group_key.clone()).or_default();
                    group.from = open_height;
                    group.epoch += 1;
                    group.toggled_at = Some(Instant::now());
                    cx.notify();
                }))
                .child(chip_header(
                    tool,
                    badge_id,
                    thumb,
                    open,
                    hover_group,
                    theme,
                    cx.entity_id(),
                )),
        );
        // The body stays mounted while the close tween shrinks over it.
        // Invocation first (what was asked), then output/diff (what
        // came back), each under its own hairline.
        if open || animating {
            if let Some(invocation) = invocation.as_deref() {
                card = card
                    .child(
                        div()
                            .h(px(DETAIL_SEPARATOR))
                            .flex_none()
                            .bg(crate::kit::theme::hairline(0.06)),
                    )
                    .child(detail_body(invocation, None, theme));
            }
            if let Some(detail) = detail.as_deref() {
                let body = match detail {
                    ToolDetail::DesktopScreenshot {
                        screenshot_path,
                        summary_lines,
                    } => self.render_desktop_screenshot_body(
                        row_id,
                        &key,
                        screenshot_path.as_ref(),
                        summary_lines,
                        theme,
                        cx,
                    ),
                    other => detail_body(other, paint.highlight, theme),
                };
                card = card
                    .child(
                        div()
                            .h(px(DETAIL_SEPARATOR))
                            .flex_none()
                            .bg(crate::kit::theme::hairline(0.06)),
                    )
                    .child(body);
            }
            if let Some((blob_ref, label)) = affordance {
                card = card.child(self.blob_affordance_row(&key, blob_ref, label, theme, cx));
            }
        }
        let card: AnyElement = if animating {
            let from = dfold.from;
            card.with_animation(
                SharedString::from(format!("{key}-tween{}", dfold.epoch)),
                RESIZE.animation(),
                move |el, t| el.h(px(motion::lerp(from, card_target, t))),
            )
            .into_any_element()
        } else {
            card.h(px(card_target)).into_any_element()
        };
        let card = div().min_w_0().flex_1().child(card);
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            // Timeline gutter: no fixed height — stretches to the card,
            // detail included.
            .child(timeline_gutter(
                running.then_some(TimelineNode::Running),
                theme,
            ))
            .children(nested_rails(tool.depth))
            .child(card)
            .into_any_element()
    }

    /// The "Show full …" row under an open detail; inert while loading.
    fn blob_affordance_row(
        &self,
        key: &SharedString,
        blob_ref: SharedString,
        label: SharedString,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let loading = matches!(
            self.blob_details.get(&blob_ref),
            Some(BlobFetch::Loading(_))
        );
        let mut row = div()
            .id(SharedString::from(format!("{key}-blob")))
            .h(px(BLOB_AFFORDANCE_HEIGHT))
            .flex_none()
            .px(px(12.0))
            .flex()
            .items_center()
            .text_size(px(10.5))
            .text_color(theme.text_faint)
            .child(label);
        if !loading {
            row = row
                .cursor_pointer()
                .hover(|s| s.text_color(theme.text_muted))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.spawn_blob_fetch(blob_ref.clone(), cx);
                    cx.notify();
                }));
        }
        row
    }
}

/// A markdown row's block: which block of which tree, and whether it is
/// still streaming.
pub(super) struct MarkdownBlockRow<'a> {
    pub(super) tree: &'a Arc<BlockTree>,
    pub(super) block_ix: usize,
    pub(super) live: bool,
}

/// A tool-group row's fields, borrowed from its [`RowKind::ToolGroup`].
pub(super) struct ToolGroupRow<'a> {
    pub(super) tools: &'a Arc<Vec<ToolItem>>,
    pub(super) auto_open: bool,
    pub(super) nested: bool,
    pub(super) skip: usize,
    pub(super) column_width: f32,
}

/// What a tool group's header, overflow row and chips share.
#[derive(Clone, Copy)]
struct ToolGroupFrame<'a> {
    row_id: &'a SharedString,
    /// The group body's open height before any click — every toggle's tween
    /// starts here.
    open_height: f32,
    theme: &'a Theme,
}

/// One chip's paint inputs (see [`Transcript::chip_paints`]).
struct ChipPaint {
    detail: Option<Arc<ToolDetail>>,
    invocation: Option<Arc<ToolDetail>>,
    affordance: Option<(SharedString, SharedString)>,
    fold: FoldState,
    open: bool,
    highlight: Option<Arc<crate::changes::DiffHighlights>>,
    screenshot_ready: bool,
}

/// Tabular numerals (`tnum`) for summary header counts.
static TABULAR_NUMS: std::sync::LazyLock<gpui::FontFeatures> =
    std::sync::LazyLock::new(|| gpui::FontFeatures(Arc::new(vec![("tnum".into(), 1)])));

/// Shared compact single-line `[icon] count` summary header for both
/// [`RowKind::Activity`] and [`RowKind::ToolGroup`]. Preserves `h(px(26.0))`
/// so analytic row heights and scroll math never shift.
fn summary_header(
    row_id: &SharedString,
    id_suffix: &str,
    open: bool,
    full_summary: SharedString,
    items: &[cypher_proto::view::SummaryItem],
    column_width: f32,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let group_name: SharedString = format!("{row_id}-sum-grp").into();
    let shown = fit_summary_items(items, column_width);
    let visible = &items[..shown];
    let hidden = &items[shown..];

    let mut strip = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(SUMMARY_ITEM_GAP))
        .min_w_0()
        .overflow_hidden()
        .font_features(TABULAR_NUMS.clone());

    let pill_bg = theme.text.opacity(SUMMARY_PILL_BG_ALPHA);
    let pill_hover_bg = theme.text.opacity(SUMMARY_PILL_HOVER_BG_ALPHA);

    for (ix, item) in visible.iter().enumerate() {
        if ix > 0 && item.kind.is_status() && !visible[ix - 1].kind.is_status() {
            strip = strip.child(
                div()
                    .flex_none()
                    .px(px(1.5))
                    .text_size(px(11.0))
                    .text_color(theme.text_faint.opacity(0.65))
                    .child("·"),
            );
        }
        // Quiet even when children failed: failures still show destructive
        // tint on the individual chips, while `outside` takes the warning tint
        // matching `permission_badge`.
        let is_outside = item.kind == cypher_proto::view::SummaryItemKind::Outside;
        let base_color = if is_outside {
            theme.warning
        } else {
            theme.text_muted
        };
        let icon_color = if is_outside {
            theme.warning
        } else {
            theme.text_muted.opacity(0.85)
        };
        let hover_color = if is_outside {
            theme.warning
        } else {
            theme.text
        };
        let show_count = item.count > 1;
        let pad_x = if show_count || item.icons.len() > 1 {
            SUMMARY_PILL_PX_WITH_COUNT
        } else {
            SUMMARY_PILL_PX_ICON_ONLY
        };
        let tip: SharedString = item.label.clone().into();
        let mut icon_cluster = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(SUMMARY_CLUSTER_ICON_GAP));
        for icon_id in &item.icons {
            icon_cluster = icon_cluster.child(
                crate::kit::icons::icon(summary_icon_path(icon_id))
                    .size(px(SUMMARY_ICON_SIZE))
                    .text_color(icon_color)
                    .group_hover(group_name.clone(), move |s| s.text_color(hover_color)),
            );
        }
        let mut pill = div()
            .id(SharedString::from(format!("{row_id}-sum-{ix}")))
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(SUMMARY_PAIR_GAP))
            .h(px(SUMMARY_PILL_HEIGHT))
            .px(px(pad_x))
            .rounded(px(SUMMARY_PILL_RADIUS))
            .bg(pill_bg)
            .text_size(px(11.5))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(base_color)
            .group_hover(group_name.clone(), move |s| {
                s.bg(pill_hover_bg).text_color(hover_color)
            })
            .child(icon_cluster)
            .tooltip(move |_, cx| {
                cx.new(|_| MessageActionTooltip { text: tip.clone() })
                    .into()
            })
            .tooltip_show_delay(Duration::from_millis(350));
        if show_count {
            let count_text: SharedString = item.count.to_string().into();
            pill = pill.child(count_text);
        }
        strip = strip.child(pill);
    }

    if !hidden.is_empty() {
        let hidden_tip: SharedString = summary_overflow_tooltip(hidden).into();
        let overflow_label: SharedString = format!("+{}", hidden.len()).into();
        let faint = theme.text_faint;
        let muted = theme.text_muted;
        strip = strip.child(
            div()
                .id(SharedString::from(format!("{row_id}-sum-more")))
                .flex_none()
                .flex()
                .items_center()
                .h(px(SUMMARY_PILL_HEIGHT))
                .px(px(SUMMARY_PILL_PX_WITH_COUNT))
                .rounded(px(SUMMARY_PILL_RADIUS))
                .bg(pill_bg)
                .text_size(px(11.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(faint)
                .group_hover(group_name.clone(), move |s| {
                    s.bg(pill_hover_bg).text_color(muted)
                })
                .child(overflow_label)
                .tooltip(move |_, cx| {
                    cx.new(|_| MessageActionTooltip {
                        text: hidden_tip.clone(),
                    })
                    .into()
                })
                .tooltip_show_delay(Duration::from_millis(350)),
        );
    }

    let chev_hover = theme.text;
    div()
        .id(SharedString::from(format!("{row_id}-{id_suffix}")))
        .group(group_name.clone())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .pr(px(4.0))
        .h(px(26.0))
        .max_w_full()
        .min_w_0()
        .overflow_hidden()
        .cursor_pointer()
        .text_size(px(12.0))
        .text_color(theme.text_muted)
        .hover(|s| s.text_color(theme.text))
        .child(
            // Flush with the text's left edge; the guide rail below hangs
            // under it. Hovering the chevron reveals the full summary line.
            div()
                .id(SharedString::from(format!("{row_id}-chev")))
                .flex_none()
                .child(
                    fold_chevron(open, theme.text_muted.opacity(0.7))
                        .group_hover(group_name, move |s| s.text_color(chev_hover)),
                )
                .tooltip(move |_, cx| {
                    cx.new(|_| MessageActionTooltip {
                        text: full_summary.clone(),
                    })
                    .into()
                })
                .tooltip_show_delay(Duration::from_millis(350)),
        )
        .child(strip)
}

/// Header (zeron tool-group.tsx): a small chevron tile centered over the
/// chips' guide rail, then the compact `[icon] count` summary strip.
fn tool_group_header(
    frame: &ToolGroupFrame<'_>,
    open: bool,
    auto_open: bool,
    summary: SharedString,
    items: &[cypher_proto::view::SummaryItem],
    column_width: f32,
    cx: &mut Context<Transcript>,
) -> gpui::Stateful<gpui::Div> {
    let ToolGroupFrame {
        row_id,
        open_height,
        theme,
    } = *frame;
    let toggle_id = row_id.clone();
    summary_header(row_id, "hdr", open, summary, items, column_width, theme).on_click(cx.listener(
        move |this, _, _, cx| {
            this.toggle_fold(toggle_id.clone(), open_height, auto_open);
            cx.notify();
        },
    ))
}

/// The "Show N earlier tool calls" / "Show fewer tool calls" row over a
/// capped group's chips.
fn tool_overflow_row(
    frame: &ToolGroupFrame<'_>,
    hidden: usize,
    cx: &mut Context<Transcript>,
) -> gpui::Div {
    let ToolGroupFrame {
        row_id,
        open_height,
        theme,
    } = *frame;
    let label = if hidden > 0 {
        format!(
            "Show {hidden} earlier tool call{}",
            if hidden == 1 { "" } else { "s" }
        )
    } else {
        "Show fewer tool calls".to_string()
    };
    let key = row_id.clone();
    let hover_bg = theme.text.opacity(TIMELINE_ROW_HOVER_ALPHA);
    let hover_color = theme.text_muted;
    div()
        .h(px(OVERFLOW_ROW_HEIGHT))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        // The timeline rail runs through this row like it does through
        // the chips, so the fold reads as part of the same stack.
        .child(timeline_gutter(None, theme).h_full())
        .child(
            div()
                .id(SharedString::from(format!("{row_id}-overflow")))
                .ml(px(6.0))
                .h(px(24.0))
                .min_w_0()
                .flex_1()
                .px(px(8.0))
                .rounded(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .cursor_pointer()
                .text_size(px(11.0))
                .text_color(theme.text_faint)
                .hover(move |s| s.bg(hover_bg).text_color(hover_color))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.tool_overflow.remove(&key) {
                        this.tool_overflow.insert(key.clone());
                    }
                    // Same trick as a detail toggle: arm the group body's
                    // height tween (open state untouched) so the chips slide
                    // in and the content below tracks them instead of
                    // teleporting. `open_height` is the pre-click height,
                    // i.e. exactly the tween's start.
                    let group = this.folds.entry(key.clone()).or_default();
                    group.from = open_height;
                    group.epoch += 1;
                    group.toggled_at = Some(Instant::now());
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_none()
                        .text_color(theme.text_faint.opacity(0.75))
                        .child("···"),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .child(SharedString::from(label)),
                ),
        )
}
