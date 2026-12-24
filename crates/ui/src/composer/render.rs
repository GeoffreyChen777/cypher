//! Render pieces and the composer's `Render` impl.

use super::*;

impl Composer {
    /// Whether the current page has an answer to advance with. Empty labels
    /// are the cancel signal on the wire, so Enter and the primary button
    /// both wait for a pick or typed text (an optional comment may be blank).
    pub(super) fn wizard_ready(&self, cx: &App) -> bool {
        self.wizard
            .as_ref()
            .is_some_and(|wizard| wizard.ready(self.input.read(cx).text()))
    }

    /// What the context gauge shows: the selected session's latest
    /// context-window reading, and whether a click compacts it (the harness
    /// has `/compact` and no turn is running). `None` — no ring at all —
    /// until the host engine has a reading (new chats, hosts on an older
    /// version), and in a Side Chat. A remote host's reading can trail a
    /// running turn by up to the session row's 20s freshness write; it
    /// catches up when the turn settles.
    fn context_ring_reading(&self, cx: &App) -> Option<context_ring::RingReading> {
        let pickers = self.pickers.read(cx);
        if pickers.is_side_chat() {
            return None;
        }
        let state = self.state.read(cx);
        let chat_id = state.selected_chat.as_deref()?;
        let usage = state.session_for(chat_id)?.context_usage?;
        let busy = state.run_live(chat_id, chrono::Utc::now());
        let compactable =
            context_ring::compactable(state.selected_chat_row(), pickers.effective_harness(cx));
        Some(context_ring::RingReading {
            usage,
            compactable,
            busy,
        })
    }

    /// The context gauge: the reading along the pill's rounded right end,
    /// round the send button and held off the border (the pill clips
    /// children to its inside), on the single-line pill and the multi-line
    /// one alike. `height` is the pill's inside; `send_bottom_inset` how far
    /// up from it the send button ends. Its tooltip, hover and click ride
    /// strips over the arc that stay outside the send button, so the button
    /// keeps its own: one up the right edge, plus, where the gauge sits in
    /// the bottom corner, one along the bottom under the button.
    fn render_edge_ring(
        &self,
        reading: crate::composer::context_ring::RingReading,
        height: f32,
        send_bottom_inset: f32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let fraction = reading.usage.fraction();
        let enabled = reading.enabled();
        let summary = reading.summary();
        let hint = reading.hint();
        // Hover-fade keys are global: one per composer.
        let fade = format!("composer-edge-ring-{}", cx.entity_id());
        let rest = theme.text_muted.opacity(0.25);
        let track = if enabled {
            motion::hover_blend(&fade, rest, theme.text_muted.opacity(0.5))
        } else {
            rest
        };
        // Inside the 1px border the corner's radius is one less (CSS's inner
        // radius), which is the curve the stroke follows.
        let corner_radius = PILL_RADIUS - PILL_BORDER_V / 2.0;
        let arc = crate::composer::context_ring::edge_arc(
            fraction,
            corner_radius,
            track,
            crate::composer::context_ring::fill_color(fraction, theme),
        )
        .absolute()
        .inset_0();
        let semicircle = crate::composer::context_ring::edge_is_semicircle(height, corner_radius);
        let zone = |id: &'static str| {
            let summary = summary.clone();
            let hint = hint.clone();
            div()
                .id(id)
                .absolute()
                .bottom_0()
                .tooltip(move |_, cx| {
                    cx.new(|_| crate::composer::context_ring::ContextRingTooltip {
                        summary: summary.clone(),
                        hint: hint.clone(),
                    })
                    .into()
                })
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .on_hover(motion::hover_listener(fade.clone()))
                        .on_click(cx.listener(|this, _, _, cx| this.compact_context(cx)))
                })
        };
        // Up the right edge: the whole end on the single line, the bottom
        // corner on a taller pill.
        let side = zone("composer-edge-ring")
            .right_0()
            .w(px(EDGE_RING_HIT_WIDTH))
            .when(semicircle, |el| el.top_0())
            .when(!semicircle, |el| el.h(px(PILL_RADIUS)));
        // Under the send button, where the corner's arc turns toward it.
        let under = (!semicircle).then(|| {
            zone("composer-edge-ring-under")
                .right(px(EDGE_RING_HIT_WIDTH))
                .w(px(PILL_RADIUS - EDGE_RING_HIT_WIDTH))
                .h(px(send_bottom_inset))
        });
        motion::fade_quick(
            "composer-edge-ring-in",
            div()
                .absolute()
                .right_0()
                .top_0()
                .bottom_0()
                .w(px(PILL_RADIUS))
                .child(arc)
                .child(side)
                .children(under),
        )
        .into_any_element()
    }

    fn render_send_button(
        &mut self,
        mode: SendButtonMode,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = Theme::of(cx);
        // Zeron composer-actions.tsx: a size-7 filled circle — up-arrow to
        // send/steer, a dark rounded square on the same light circle to stop.
        match mode {
            SendButtonMode::Stop => div()
                .id("composer-stop")
                .size(px(SEND_BUTTON_SIZE))
                .flex_none()
                .rounded_full()
                .bg(theme.text)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.opacity(0.85))
                .on_click(cx.listener(|this, _, _, cx| this.interrupt(cx)))
                .child(div().size(px(11.0)).rounded(px(3.0)).bg(theme.bg))
                .into_any_element(),
            SendButtonMode::Send | SendButtonMode::Steer => {
                // Dimmed and inert while no project is picked or the chat's
                // runtime can't start (`send_blocked` also gates
                // `on_submit`, so Enter is a no-op too).
                let blocked = self.send_blocked(cx);
                div()
                    .id("composer-send")
                    .size(px(SEND_BUTTON_SIZE))
                    .flex_none()
                    .rounded_full()
                    .bg(theme.text)
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(blocked, |el| el.opacity(0.35))
                    .when(!blocked, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.opacity(0.85))
                            .on_click(cx.listener(|this, _, _, cx| this.on_submit(cx)))
                    })
                    .child(
                        crate::kit::icons::icon(crate::kit::icons::ARROW_UP)
                            .size(px(14.0))
                            .text_color(theme.bg),
                    )
                    .into_any_element()
            }
        }
    }
}

/// Focus lands on the prompt input, or on a question card without a text
/// field (window-level focus fallbacks — e.g. after
/// the focused terminal panel is hidden — route here).
impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        // A card with no text field (every permission request) stands in
        // for the input, so wherever focus lands on this composer (switching
        // chats, recovering lost focus) its shortcuts work without a click.
        if self
            .wizard
            .as_ref()
            .and_then(|wizard| wizard.current())
            .is_some_and(wizard_pick_only)
        {
            return self.wizard_focus.clone();
        }
        self.input.focus_handle(cx)
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.style_relayout_passes > 0 {
            self.style_relayout_passes -= 1;
            let entity = cx.entity_id();
            window.on_next_frame(move |_, cx| cx.notify(entity));
        }
        let theme = crate::appearance::chat_style::theme(cx);
        let wide = crate::appearance::chat_style::settings(cx).wide;
        let compact_height = compact_height_for_line(
            crate::appearance::chat_style::settings(cx).input_line_height(),
        );
        let wizard_active = self.wizard.is_some();
        self.close_unfocused_popups(wizard_active, window, cx);
        self.sync_goal_watch(cx);
        let mode = self.button_mode(cx);
        let layout = self.update_layout_mode(cx);
        let container = self.render_notices(mode, wide, &theme, cx);

        if wizard_active {
            // A card with no text field (every permission request) takes the
            // keyboard, so its shortcuts work without a click; but only from
            // this composer, never from a terminal or another chat.
            if std::mem::take(&mut self.wizard_focus_pending)
                && (self.input.focus_handle(cx).is_focused(window) || window.focused(cx).is_none())
            {
                self.wizard_focus.focus(window, cx);
            }
            // A card that follows an answer swaps straight in: the composer
            // came back a moment ago, and fading this one over it is what the
            // eye reads as a flicker (see [`WIZARD_HANDOFF_QUIET_MS`]).
            let quiet = self
                .wizard
                .as_ref()
                .is_some_and(|wizard| wizard.quiet_entry);
            let wizard = div().w_full().min_w_0().child(self.render_wizard(cx));
            let container = container.relative().child(question_card::measure_height(
                self.wizard_total_height.clone(),
            ));
            let container = container.child(if quiet {
                wizard.into_any_element()
            } else {
                motion::fade_quick("composer-wizard", wizard).into_any_element()
            });
            // A block wrapper settles the column's width (`w_full`, capped,
            // centered) before its height. Laid out straight in the chrome
            // stack, the column's height was measured at the stack's full
            // width, where the card's text wraps into fewer lines, so the
            // card ran past the window's bottom edge.
            return div().w_full().child(container);
        }

        // New chats always use the expanded layout: the repo/branch pickers
        // need the full-width actions row (zeron composer-actions.tsx
        // `mustExpand = isNew || …`).
        let expanded = layout.expanded || layout.new_chat;
        let frame = self.advance_pill_morph(expanded, &layout, compact_height, window);
        let body = self.render_pill(&frame, mode, &theme, cx);
        let container = container.child(self.render_pill_stack(body, &theme));
        // Branch/worktree toolbar under the pill (t3code BranchToolbar): the
        // checkout-kind selector + ref picker for new sessions, read-only
        // labels once the session exists. Git spaces only.
        let footer = self
            .pickers
            .update(cx, |pickers, cx| pickers.render_footer(cx));
        let container = match footer {
            Some(footer) => container.child(footer),
            None => container,
        };
        self.with_preview(container, window, cx)
    }
}

/// This frame's input measurements and layout mode, after the flip state
/// machine has run.
struct LayoutFrame {
    last_width: f32,
    content_height: f32,
    new_chat: bool,
    now_ms: f32,
    expanded: bool,
}

/// The pill's geometry this frame, mid-morph or settled.
struct PillFrame {
    expanded: bool,
    compact_height: f32,
    base_height: f32,
    pill_height: f32,
    morph_t: f32,
    morphing: bool,
}

/// The pieces both pill layouts arrange.
struct PillParts {
    pill: gpui::Div,
    strip: Option<gpui::Div>,
    new_topic_button: Option<AnyElement>,
    send_button: AnyElement,
    edge_ring: Option<AnyElement>,
    cluster_dy: f32,
}

impl Composer {
    /// Completion popups never outlive the input's focus, nor show under the
    /// question card.
    fn close_unfocused_popups(
        &mut self,
        wizard_active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mention.token.is_some()
            && (wizard_active || !self.input.focus_handle(cx).is_focused(window))
        {
            self.reset_mention(None, cx);
        }
        if self.slash.token.is_some()
            && (wizard_active || !self.input.focus_handle(cx).is_focused(window))
        {
            self.reset_slash(None, cx);
        }
        if self.issue.token.is_some()
            && (wizard_active || !self.input.focus_handle(cx).is_focused(window))
        {
            self.reset_issue(None, cx);
        }
    }

    /// The compact/expanded state machine: read the input's measurements,
    /// track resizes, flip the mode when the text no longer fits, and step
    /// the height morph. At most one flip per layout pass.
    fn update_layout_mode(&mut self, cx: &mut Context<Self>) -> LayoutFrame {
        let (text_width, has_newline, content_height, last_width, epoch) = {
            let input = self.input.read(cx);
            (
                input.measured_text_width(),
                input.has_newline(),
                input.measured_content_height(),
                input.last_width,
                input.layout_epoch,
            )
        };
        // Narrow tile: the Traits chip steps aside (last frame's pill width —
        // independent of the chips, so the gate can't feed back on itself).
        let pill_width = self.pill_width.get();
        let narrow = pill_width > 0.0 && pill_width < NARROW_PILL_WIDTH;
        self.pickers
            .update(cx, |pickers, cx| pickers.set_narrow(narrow, cx));
        let now = Instant::now();
        // Only measurements taken *after* the last flip may drive the next one
        // (at most one flip per layout pass — a flip invalidates the widths).
        let measured_since_flip = epoch > self.flip_epoch && last_width > 0.0;
        if measured_since_flip {
            // A same-mode width change is an interactive window/pane resize:
            // freeze the mode until sizes settle for RESIZE_SETTLE_MS.
            if self.last_seen_width > 0.0 && (last_width - self.last_seen_width).abs() > 0.5 {
                self.width_changed_at = Some(now);
            }
            self.last_seen_width = last_width;
            if self.expanded_mode {
                if self.expanded_anchor <= 0.0 {
                    self.expanded_anchor = last_width;
                }
            } else {
                // The compact pill's content box is the layout-stable capacity
                // both thresholds measure against.
                self.compact_capacity = last_width - 8.0;
            }
        }
        let resizing = self
            .width_changed_at
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(RESIZE_SETTLE_MS));
        if resizing && self.settle_task.is_none() {
            // Re-evaluate once the settle window has passed.
            self.settle_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(RESIZE_SETTLE_MS + 20))
                    .await;
                this.update(cx, |composer, cx| {
                    composer.settle_task = None;
                    cx.notify();
                })
                .ok();
            }));
        }
        // Layout-stable compact capacity: measured directly while compact;
        // while expanded, the learned value shifted by any container resize
        // (the expanded input width tracks the container 1:1).
        let capacity = if !self.expanded_mode {
            if last_width > 0.0 {
                last_width - 8.0
            } else {
                f32::MAX // before first measure default to compact
            }
        } else if self.compact_capacity > 0.0 {
            if self.expanded_anchor > 0.0 && last_width > 0.0 {
                self.compact_capacity + (last_width - self.expanded_anchor)
            } else {
                self.compact_capacity
            }
        } else {
            f32::MAX
        };
        let next = composer_flip(
            self.expanded_mode,
            text_width,
            capacity,
            has_newline,
            resizing,
        );
        let committed_flip = next != self.expanded_mode && measured_since_flip;
        if committed_flip {
            self.expanded_mode = next;
            self.flip_epoch = epoch;
            self.expanded_anchor = 0.0;
            // The mode change moves the input width; don't read that jump as
            // an interactive resize.
            self.last_seen_width = 0.0;
        }
        // New chats render expanded regardless of `expanded_mode` (see below),
        // so a mode flip there changes nothing visible — never morph it.
        let new_chat = self.state.read(cx).selected_chat.is_none();
        // Morph clock in ms.
        let now_ms = self.morph_clock.elapsed().as_secs_f32() * 1000.0;
        let route_snap = self
            .route_snap_until
            .is_some_and(|until| Instant::now() < until);
        self.flip_morph = flip_morph_step(
            self.flip_morph,
            committed_flip && !new_chat,
            self.last_rendered_height,
            now_ms,
            motion::reduced_motion(cx),
            route_snap,
        );
        LayoutFrame {
            last_width,
            content_height,
            new_chat,
            now_ms,
            expanded: self.expanded_mode,
        }
    }

    /// The composer column with its notices: the send failure, a failed
    /// durable delivery, and the turn-boundary steering hint.
    fn render_notices(
        &self,
        mode: SendButtonMode,
        wide: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let failure = self.failure.clone();
        let sent_outcome = if matches!(self.transport, ComposerTransport::Main) {
            self.sent_outcome_line(cx)
        } else {
            None
        };
        let failed_delivery = if matches!(self.transport, ComposerTransport::Main) {
            self.state.read(cx).failed_commands().into_iter().next()
        } else {
            None
        };
        // Centered composer column (zeron `mx-auto w-full max-w-3xl`). It
        // floats over the transcript's bottom, so a press here must not also
        // select the transcript text under it.
        let container = crate::markdown::render::shield_selection(div())
            .w_full()
            .when(!wide, |el| {
                el.max_w(px(crate::appearance::chat_style::COMPOSER_WIDTH))
            })
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(Theme::SPACE_SM))
            .px(px(
                if wide && matches!(self.transport, ComposerTransport::Main) {
                    48.0
                } else {
                    Theme::SPACE_LG
                },
            ))
            .pb(px(Theme::SPACE_LG))
            .when_some(sent_outcome, |el, line| {
                // The host's word on the last answer or Stop: neutral ink,
                // like every status line.
                el.child(
                    div()
                        .id("composer-sent-outcome")
                        .mt(px(6.0))
                        .px(px(12.0))
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme.text_muted)
                        .child(line),
                )
            })
            .when_some(failure, |el, message| {
                el.child(failure_notice(message, theme, cx))
            });
        // An Antigravity chat (or a pick onto it) whose host can't start one
        // yet: said here, before the send, in the status lines' neutral ink,
        // with the way to turn permission control on.
        let agy_blocker = if matches!(self.transport, ComposerTransport::Main) {
            self.pickers.read(cx).agy_send_blocker(cx)
        } else {
            None
        };
        let container = container.when_some(agy_blocker, |el, (line, device)| {
            el.child(
                div()
                    .id("composer-agy-permission-control")
                    .debug_selector(|| "composer-agy-permission-control".into())
                    .mt(px(6.0))
                    .px(px(12.0))
                    .flex()
                    .items_start()
                    .gap(px(10.0))
                    .text_size(px(12.0))
                    .line_height(px(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(theme.text_muted)
                            .child(line),
                    )
                    .child(
                        div()
                            .id("composer-open-permissions")
                            .debug_selector(|| "composer-open-permissions".into())
                            .flex_none()
                            .cursor_pointer()
                            .text_color(theme.text)
                            .hover(|s| s.opacity(0.75))
                            .child("Open Permissions")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ComposerEvent::OpenPermissionSettings {
                                    target_device: device.clone(),
                                });
                            })),
                    ),
            )
        });
        // The chat's goal, above everything that belongs to this message.
        let container = match self.render_goal_strip(theme, cx) {
            Some(strip) => container.child(strip),
            None => container,
        };
        let container = container.when_some(failed_delivery, |el, failed| {
            el.child(delivery_failure_notice(failed, theme, cx))
        });

        // Turn-boundary steering notice: for agents without mid-turn
        // injection, a "steer" is queued and applies when the current turn
        // finishes. Without this hint the queue reads as a dropped steer.
        let steer_queues = mode == SendButtonMode::Steer
            && self.pickers.read(cx).resolved_steering_mode(cx)
                == Some(cypher_proto::SteeringMode::TurnBoundary);
        container.when(steer_queues, |el| {
            el.child(
                div()
                    .mt(px(6.0))
                    .px(px(12.0))
                    .text_size(px(11.0))
                    .line_height(px(15.0))
                    .text_color(theme.text_muted.opacity(0.8))
                    .child("This agent can't be steered mid-turn — your message will be queued and sent when the current turn finishes."),
            )
        })
    }

    /// Committed-height morph: the layout below is already the NEW mode's;
    /// only the pill's height (and the entrance fade/text glide driven by
    /// `morph_t`) animates. Steady state renders exactly the target.
    /// Staged attachments add the wrap strip's height to the pill in BOTH
    /// modes (attachment-ui.tsx AttachmentStrip sits above the input row).
    fn advance_pill_morph(
        &mut self,
        expanded: bool,
        layout: &LayoutFrame,
        compact_height: f32,
        window: &mut Window,
    ) -> PillFrame {
        let now_ms = layout.now_ms;
        let staged_images = self.staged().iter().filter(|a| a.image().is_some()).count();
        let staged_files = self.staged().len() - staged_images;
        let strip_width_hint = if layout.last_width > 0.0 {
            layout.last_width
        } else {
            720.0
        };
        let strip_h = attachment_strip_height(staged_images, staged_files, strip_width_hint);
        let base_height = if expanded {
            composer_total_height(layout.content_height)
        } else {
            compact_height
        };
        let target_height = base_height + strip_h;
        let (pill_height, morph_t, morphing) = match self.flip_morph {
            Some(m) if !m.done(now_ms) => {
                (m.height(target_height, now_ms), m.progress(now_ms), true)
            }
            _ => (target_height, 1.0, false),
        };
        if !morphing {
            self.flip_morph = None;
        } else {
            // Manual tween drive: keep frames coming (shell.rs motion_active).
            window.request_animation_frame();
        }
        self.last_rendered_height = pill_height;
        PillFrame {
            expanded,
            compact_height,
            base_height,
            pill_height,
            morph_t,
            morphing,
        }
    }

    /// Quiet 1-click "New topic" button shown in the composer bar while a
    /// workspace's focused topic is `Working`, matching the send circle's
    /// height with an inward concentric right arc hugging the circular
    /// send/stop button and showing the `⌘↵` shortcut inline.
    fn render_busy_new_topic_button(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bot_id =
            busy_new_topic_bot_id(self.state.read(cx), &self.transport, self.run_live(cx))?;
        let has_draft = !self.input.read(cx).text().trim().is_empty();
        let shortcut = if cfg!(target_os = "macos") {
            "⌘↵"
        } else {
            "Ctrl↵"
        };
        let tip: SharedString = if has_draft {
            format!("Start a new topic with this message ({shortcut})").into()
        } else {
            format!("Start a new parallel topic ({shortcut})").into()
        };
        let key = format!("composer-new-topic-{}", cx.entity_id());
        // Both compact and expanded action clusters place `4.0px` (`gap(4.0)`)
        // between `new_topic_button` and `send_button`. Extending the painted
        // canvas `4.0 + overlap` past the button's layout box wraps the concave
        // right arc concentrically around `send_button` without negative flex
        // margins or extra flex wrappers.
        const CLUSTER_GAP: f32 = 4.0;
        let (_, overlap, _) = hugging_pill_metrics(SEND_BUTTON_SIZE, HUG_GAP, HUG_FILLET);
        let overhang = CLUSTER_GAP + overlap;
        let waist_beyond_box = (CLUSTER_GAP - HUG_GAP).max(0.0);
        let fill = motion::hover_blend(
            &key,
            crate::kit::theme::ink(0.06),
            crate::kit::theme::ink(0.12),
        );
        let shape = gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let width = f32::from(bounds.size.width);
                let height = f32::from(bounds.size.height);
                if width <= 1.0 || height <= 1.0 {
                    return;
                }
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                let points: Vec<_> = hugging_pill_outline(width, height, HUG_GAP, HUG_FILLET)
                    .into_iter()
                    .map(|(x, y)| gpui::point(px(ox + x), px(oy + y)))
                    .collect();
                let mut builder = gpui::PathBuilder::fill();
                builder.add_polygon(&points, true);
                if let Ok(path) = builder.build() {
                    window.paint_path(path, fill);
                }
            },
        )
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right(px(-overhang));
        Some(
            div()
                .id("composer-new-topic")
                .debug_selector(|| "composer-new-topic".into())
                .relative()
                .flex_none()
                .h(px(SEND_BUTTON_SIZE))
                .pl(px(11.0))
                .pr(px((11.0 - waist_beyond_box).max(6.0)))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .cursor_pointer()
                .on_hover(motion::hover_listener(key.clone()))
                .tooltip(move |_, cx| cx.new(|_| BusyTopicTooltip(tip.clone())).into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.trigger_new_topic(bot_id.clone(), cx);
                }))
                .child(shape)
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_size(px(11.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(motion::hover_blend(&key, theme.text_muted, theme.text))
                        .child(SharedString::from("New topic")),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_size(px(10.5))
                        .text_color(motion::hover_blend(
                            &key,
                            theme.text_muted.opacity(0.65),
                            theme.text_muted,
                        ))
                        .child(SharedString::from(shortcut)),
                )
                .into_any_element(),
        )
    }

    /// The pill and everything inside it, in the frame's layout mode.
    fn render_pill(
        &mut self,
        frame: &PillFrame,
        mode: SendButtonMode,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let new_topic_button = self.render_busy_new_topic_button(theme, cx);
        let send_button = self.render_send_button(mode, cx);
        // Attaching lives in the `/` menu (Attach files), not on the pill;
        // paste and drop feed the same strip.
        // Staged-thumbnail strip (attachment-ui.tsx AttachmentStrip), above
        // the input inside the pill in both modes.
        let strip = self.render_attachment_strip(theme, cx);

        // The pill chrome (zeron composer.tsx): `rounded-[26px] border
        // border-white/[0.08] bg-white/[0.03] shadow-xl` — a floating pill with
        // a hairline over a faint wash, never a solid grey box. Picker chips
        // and the send circle live INSIDE the pill.
        let pill_bg = theme.input_glass_bg();
        // Its shadow is not a box shadow: that paints BEHIND the translucent
        // fill and shows through as an inner glow (theme.rs's
        // card_selected_shadows lesson; user report). See `pill_shadow` below.
        let pill_width = self.pill_width.clone();
        let pill = div()
            .relative()
            .rounded(px(PILL_RADIUS))
            .bg(pill_bg)
            .border_1()
            .border_color(theme.border)
            .child(
                gpui::canvas(
                    move |bounds, window, _| {
                        let width = f32::from(bounds.size.width);
                        if (width - pill_width.get()).abs() > 0.5 {
                            pill_width.set(width);
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        // The pill's bottom edge is stationary on screen (the composer sits at
        // the bottom of the shell column; growth moves the TOP edge), so the
        // controls pin to the bottom and only the text glides with the reveal
        // (the send/attach/chips must not ride the height, and none of them
        // fade — the full cluster stays visible throughout).
        let cluster_dy = morph_cluster_dy(frame.morph_t);
        // The context gauge round the send button, drawn once a mode change
        // has landed: mid-morph the pill's end is still the old one's shape.
        // The send button's bottom inset: centered in the compact row, or in
        // the expanded actions row's 32px zone above its 10px bottom pad.
        let send_bottom_inset = if frame.expanded {
            10.0 + (ACTIONS_ROW_HEIGHT - 4.0 - 10.0 - SEND_BUTTON_SIZE) / 2.0
        } else {
            (frame.compact_height - PILL_BORDER_V - SEND_BUTTON_SIZE) / 2.0
        };
        let edge_ring = (!frame.morphing)
            .then(|| self.context_ring_reading(cx))
            .flatten()
            .map(|reading| {
                self.render_edge_ring(
                    reading,
                    frame.pill_height - PILL_BORDER_V,
                    send_bottom_inset,
                    theme,
                    cx,
                )
            });
        let parts = PillParts {
            pill,
            strip,
            new_topic_button,
            send_button,
            edge_ring,
            cluster_dy,
        };
        if frame.expanded {
            self.render_pill_expanded(parts, frame, theme, cx)
        } else {
            self.render_pill_compact(parts, frame, theme, cx)
        }
    }

    /// Expanded: textarea on top (`px-4 pb-1 pt-4`), actions row
    /// (`px-3 pb-2.5 pt-1`, h-8 chips → 46px) ABSOLUTE at the pill's
    /// stationary bottom — constant screen-y through the morph, with
    /// the 2.5px compact↔expanded centering delta gliding out. The
    /// text container is laid out at TARGET size (committed layout
    /// never reflows mid-tween — the caret can't jump); its top pad
    /// eases 12→16 so the first line glides from its compact resting
    /// place. The whole control cluster stays at full alpha — chips,
    /// attach and send are all (near-)stationary on the bottom anchor.
    fn render_pill_expanded(
        &self,
        parts: PillParts,
        frame: &PillFrame,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let PillParts {
            pill,
            strip,
            new_topic_button,
            send_button,
            edge_ring,
            cluster_dy,
        } = parts;
        let text_pt = morph_text_pad(frame.morph_t);
        pill.h(px(frame.pill_height))
            .overflow_hidden()
            .relative()
            .flex()
            .flex_col()
            .children(strip)
            .child(
                div()
                    .h(px(
                        (frame.base_height - PILL_BORDER_V - ACTIONS_ROW_HEIGHT).max(0.0)
                    ))
                    .px(px(16.0))
                    .pt(px(text_pt))
                    .pb(px(4.0))
                    .child(self.render_input_with_completion(theme, cx)),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(-cluster_dy))
                    .h(px(ACTIONS_ROW_HEIGHT))
                    .flex()
                    .flex_row()
                    .items_center()
                    // Shared cluster metrics (see CLUSTER_INSET): gap-1
                    // internals and the right inset (12) are the compact
                    // ones, so the buttons never step sideways.
                    .gap(px(4.0))
                    .pl(px(12.0))
                    .pr(px(CLUSTER_INSET))
                    .pt(px(4.0))
                    .pb(px(10.0))
                    .child(div().flex_1().min_w_0().child(self.pickers.clone()))
                    .children(new_topic_button)
                    .child(send_button),
            )
            .children(edge_ring)
    }

    /// Compact pill: input and the actions cluster on one 47px line
    /// (`py-3 pl-4 pr-2` textarea, `gap-2 py-1.5 pl-1 pr-2` cluster;
    /// the 22.75px line centers to the same 12px inset as `py-3`).
    /// The row is BOTTOM-justified: during the collapse morph the pill
    /// top sweeps down over a stationary row, the text walks down from
    /// its expanded resting place via a decaying relative offset, and
    /// the whole inline cluster (chips + send) holds its spot at
    /// full alpha (2.5px centering delta gliding in).
    fn render_pill_compact(
        &self,
        parts: PillParts,
        frame: &PillFrame,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let PillParts {
            pill,
            strip,
            new_topic_button,
            send_button,
            edge_ring,
            cluster_dy,
        } = parts;
        let text_glide = match self.flip_morph {
            Some(m) if frame.morphing => collapse_text_glide(m.from, frame.morph_t),
            _ => 0.0,
        };
        pill.h(px(frame.pill_height))
            .overflow_hidden()
            .flex()
            .flex_col()
            .justify_end()
            .children(strip)
            .child(
                div()
                    .h(px(frame.compact_height - PILL_BORDER_V))
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            // Narrow tiles: the cluster's chips shrink
                            // before the input loses its last word.
                            .min_w(px(96.0))
                            .pl(px(16.0))
                            .pr(px(8.0))
                            .relative()
                            .top(px(-text_glide))
                            .child(self.render_input_with_completion(theme, cx)),
                    )
                    .child(
                        div()
                            // Shrinkable (basis = content): the picker
                            // chips ellipsize under row pressure.
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            // Shared cluster metrics (`gap-1 pl-1`, zeron
                            // composer-actions.tsx): identical internals
                            // to expanded, right inset included
                            // (CLUSTER_INSET).
                            .gap(px(4.0))
                            .pl(px(4.0))
                            .pr(px(CLUSTER_INSET))
                            .relative()
                            .top(px(-cluster_dy))
                            .child(div().min_w_0().child(self.pickers.clone()))
                            .children(new_topic_button)
                            .child(send_button),
                    ),
            )
            .children(edge_ring)
    }

    /// The pill frosted over the transcript, with its soft lift shadow.
    pub(super) fn render_pill_stack(&self, body: gpui::Div, theme: &Theme) -> gpui::Div {
        // The file dropzone lives in the shell (the whole conversation column,
        // not just the pill — shell.rs `chat-dropzone`); drops land back here
        // via `add_paths`.
        // Frosted: the pill backdrop-blurs the transcript scrolling under it
        // (the popover glass treatment; radius matches the pill's rounding).
        let frosted = crate::kit::frost::frosted(
            PILL_RADIUS,
            16.0,
            // Handed back by an answer, the composer returns instantly — the
            // same swap, from the other side.
            if self.input_swap_instant {
                body.into_any_element()
            } else {
                motion::fade_quick("composer-input", body).into_any_element()
            },
        );
        // The pill's lift: a soft shadow around it, never under it, painted
        // after the frost so the blur never samples it. It follows the pill
        // through every height change (absolute over the same box).
        let reach = PILL_SHADOW_REACH;
        let pill_shadow = div()
            .absolute()
            .top(px(-reach.top))
            .bottom(px(-reach.bottom))
            .left(px(-reach.side))
            .right(px(-reach.side))
            .child(
                crate::kit::soft_shadow::outside_shadow(PILL_RADIUS, reach, theme.lift_shadow())
                    .size_full(),
            );
        let pill_shadow = if self.input_swap_instant {
            pill_shadow.into_any_element()
        } else {
            motion::fade_quick("composer-input-shadow", pill_shadow).into_any_element()
        };
        div()
            .relative()
            .flex()
            .flex_col()
            .child(frosted)
            .child(pill_shadow)
    }

    /// Full-size preview of a staged thumbnail (AttachmentPreviewDialog).
    fn with_preview(
        &mut self,
        container: gpui::Div,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        if let Some(preview) = self.preview.clone() {
            if std::mem::take(&mut self.preview_focus_pending) {
                window.focus(&self.preview_focus, cx);
            }
            let weak = cx.weak_entity();
            return container.child(attachments::lightbox(
                window.viewport_size(),
                &preview,
                &self.preview_focus,
                move |window, cx| {
                    // Hand focus back to the input so typing (and the next
                    // Escape) lands where it did before the lightbox opened.
                    if let Ok(input_focus) = weak.update(cx, |this, cx| {
                        this.preview = None;
                        cx.notify();
                        this.input.read(cx).focus_handle.clone()
                    }) {
                        window.focus(&input_focus, cx);
                    }
                },
            ));
        }
        container
    }
}

/// Concentric gap between the circular send/stop button and the hugging
/// "New topic" button's concave right arc.
const HUG_GAP: f32 = 2.75;
/// Smooth tangent fillet radius at the top-right and bottom-right horn tips
/// where the top/bottom edges meet the concave circular arc.
const HUG_FILLET: f32 = 1.5;

/// Derived geometry for a `height`-tall pill whose right edge curves inward
/// concentrically around a circular button of diameter `height`:
/// `(dx, overlap, scoop)` where `dx` is the horizontal center-to-center
/// distance from the horn fillet to the send circle, `overlap` is how far the
/// horn tips wrap past the send circle's left edge, and `scoop` is how far the
/// concave waist indents from the button's right edge.
pub(super) fn hugging_pill_metrics(height: f32, gap: f32, fillet: f32) -> (f32, f32, f32) {
    let r = height / 2.0;
    let r_cut = r + gap.max(0.0);
    let rf = fillet.clamp(0.0, r * 0.45);
    let dx = ((r_cut + rf).powi(2) - (r - rf).powi(2)).max(0.0).sqrt();
    let overlap = (r + rf - dx).max(0.0);
    let scoop = (r_cut + rf - dx).max(0.0);
    (dx, overlap, scoop)
}

/// Closed clockwise polygon outline (origin `(0, 0)`, +x right, +y down) for a
/// left-rounded pill with an inward circular right arc of radius `height/2 + gap`
/// concentrically hugging a circular send button of diameter `height`.
pub(super) fn hugging_pill_outline(
    width: f32,
    height: f32,
    gap: f32,
    fillet: f32,
) -> Vec<(f32, f32)> {
    use std::f32::consts::{FRAC_PI_2, PI};
    let r = height / 2.0;
    let r_cut = r + gap.max(0.0);
    let rf = fillet.clamp(0.0, r * 0.45);
    let (dx, _, _) = hugging_pill_metrics(height, gap, rf);
    let left_cx = r.min(width * 0.5);
    let fillet_x = (width - rf).max(left_cx);
    let cut_cx = fillet_x + dx;
    let alpha = (r - rf).atan2(dx);

    let mut pts = Vec::with_capacity(68);
    // 1. Left semicircle: bottom (pi/2) -> left (pi) -> top (3*pi/2).
    const LEFT_STEPS: usize = 24;
    for i in 0..=LEFT_STEPS {
        let t = i as f32 / LEFT_STEPS as f32;
        let a = FRAC_PI_2 + PI * t;
        pts.push((left_cx + r * a.cos(), r + r * a.sin()));
    }
    // 2. Top-right convex fillet: top (-pi/2) -> tangent (+alpha).
    const FILLET_STEPS: usize = 8;
    if rf > 0.01 {
        for i in 0..=FILLET_STEPS {
            let t = i as f32 / FILLET_STEPS as f32;
            let a = -FRAC_PI_2 + (FRAC_PI_2 + alpha) * t;
            pts.push((fillet_x + rf * a.cos(), rf + rf * a.sin()));
        }
    } else {
        pts.push((fillet_x, 0.0));
    }
    // 3. Concave right arc hugging the send circle: top tangent (pi + alpha)
    //    counter-clockwise through the waist (pi) to bottom tangent (pi - alpha).
    const CUT_STEPS: usize = 24;
    for i in 1..CUT_STEPS {
        let t = i as f32 / CUT_STEPS as f32;
        let a = (PI + alpha) - (2.0 * alpha) * t;
        pts.push((cut_cx + r_cut * a.cos(), r + r_cut * a.sin()));
    }
    // 4. Bottom-right convex fillet: tangent (-alpha) -> bottom (+pi/2).
    if rf > 0.01 {
        for i in 0..=FILLET_STEPS {
            let t = i as f32 / FILLET_STEPS as f32;
            let a = -alpha + (FRAC_PI_2 + alpha) * t;
            pts.push((fillet_x + rf * a.cos(), height - rf + rf * a.sin()));
        }
    } else {
        pts.push((fillet_x, height));
    }
    pts
}

/// Compact tooltip for the busy workspace composer's "New topic" button.
struct BusyTopicTooltip(SharedString);

impl Render for BusyTopicTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        motion::fade_quick(
            "composer-new-topic-tooltip",
            div()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(theme.border_strong)
                .bg(theme.surface_raised)
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .child(self.0.clone()),
        )
    }
}

/// zeron composer.tsx `Notice` (matches the transcript ErrorChip palette):
/// `flex items-start gap-2 rounded-xl border px-3 py-2 text-[12px]
/// leading-snug` with a 14px DangerTriangle — a subtle tinted wash, not a
/// bare red stroke. Amber for the offline-ish case (engine not connected),
/// red for send/run failures. Click dismisses.
fn failure_notice(
    message: SharedString,
    theme: &Theme,
    cx: &mut Context<Composer>,
) -> gpui::Stateful<gpui::Div> {
    let offline = message.as_ref() == "Engine not connected";
    let (border_c, wash, text_c) = if offline {
        let amber = theme.warning; // amber-400
        let amber_200 = theme.warning_muted;
        (
            amber.opacity(0.16),
            amber.opacity(0.05),
            amber_200.opacity(0.9),
        )
    } else {
        let danger = theme.danger; // red-400
        let red_300 = theme.danger_muted;
        (
            danger.opacity(0.16),
            danger.opacity(0.05),
            red_300.opacity(0.9),
        )
    };
    div()
        .id("composer-failure")
        .mx(px(4.0))
        .mt(px(6.0))
        .flex()
        .items_start()
        .gap(px(8.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(border_c)
        .bg(wash)
        .px(px(12.0))
        .py(px(8.0))
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(text_c)
        .cursor_pointer()
        .on_click(cx.listener(|this, _, _, cx| {
            this.failure = None;
            cx.notify();
        }))
        .child(
            crate::kit::icons::icon(crate::kit::icons::DANGER_TRIANGLE)
                .size(px(14.0))
                .mt(px(2.0))
                .text_color(text_c),
        )
        .child(div().min_w_0().child(message))
}

/// A durable send the host failed: its prompt, the host's resolution, Retry,
/// and × to dismiss it.
fn delivery_failure_notice(
    failed: crate::state::FailedCommand,
    theme: &Theme,
    cx: &mut Context<Composer>,
) -> gpui::Stateful<gpui::Div> {
    let command_id = failed.command_id.clone();
    let dismiss_id = failed.command_id.clone();
    let resolution = failed
        .resolution
        .clone()
        .unwrap_or_else(|| "The host did not complete this send.".into());
    div()
        .id("composer-delivery-failure")
        .mx(px(4.0))
        .mt(px(6.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(theme.danger.opacity(0.16))
        .bg(theme.danger.opacity(0.05))
        .px(px(12.0))
        .py(px(8.0))
        .text_size(px(12.0))
        .text_color(theme.danger_muted.opacity(0.9))
        .child(
            crate::kit::icons::icon(crate::kit::icons::DANGER_TRIANGLE)
                .size(px(14.0))
                .text_color(theme.danger_muted.opacity(0.9)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .truncate()
                        .child(format!("Send failed: {}", failed.prompt)),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(resolution),
                ),
        )
        .child(
            div()
                .id("composer-delivery-retry")
                .flex_none()
                .rounded(px(7.0))
                .bg(theme.danger.opacity(0.12))
                .px(px(9.0))
                .py(px(5.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme.danger.opacity(0.18)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.retry_failed_command(command_id.clone(), cx);
                }))
                .child("Retry"),
        )
        .child(
            div()
                .id("composer-delivery-dismiss")
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.0))
                .rounded(px(7.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme.danger.opacity(0.18)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.dismiss_failed_command(dismiss_id.clone(), cx);
                }))
                .child(
                    crate::kit::icons::icon(crate::kit::icons::CLOSE)
                        .size(px(14.0))
                        .text_color(theme.danger_muted.opacity(0.9)),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hugging_pill_outline_is_concentric_with_send_circle() {
        let h = SEND_BUTTON_SIZE;
        let w = 104.0;
        let r = h / 2.0;
        let (_, overlap, scoop) = hugging_pill_metrics(h, HUG_GAP, HUG_FILLET);
        assert!(
            overlap > 2.0,
            "horn tips should wrap past the send circle's left edge: {overlap}"
        );
        assert!(
            (scoop - overlap - HUG_GAP).abs() < 1e-4,
            "scoop ({scoop}) - overlap ({overlap}) should equal HUG_GAP ({HUG_GAP})"
        );
        let pts = hugging_pill_outline(w, h, HUG_GAP, HUG_FILLET);
        assert!(pts.len() >= 50);
        // Bounding height matches the send circle's exact diameter.
        let min_y = pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
        let max_y = pts.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
        assert!(min_y.abs() < 1e-4);
        assert!((max_y - h).abs() < 1e-4);
        // Every vertex along the concave right arc lies at exact radius
        // `r + HUG_GAP` from the adjacent send circle's center `(w - overlap + r, r)`.
        let send_cx = w - overlap + r;
        let send_cy = r;
        let concave_start = 25 + 9; // left semicircle (25) + top-right fillet (9)
        let concave_end = concave_start + 23; // 23 interior vertices on the concave arc
        for &(x, y) in &pts[concave_start..concave_end] {
            let dist = ((x - send_cx).powi(2) + (y - send_cy).powi(2)).sqrt();
            assert!(
                (dist - (r + HUG_GAP)).abs() < 0.01,
                "concave arc vertex ({x:.3}, {y:.3}) distance {dist:.4} != {:.4}",
                r + HUG_GAP
            );
        }
    }
}
