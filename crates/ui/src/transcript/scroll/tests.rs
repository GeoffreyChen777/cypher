//! Wheel input against a real [`Transcript`] in a test window: layout, the
//! list's wheel path, the spring and the own-turn hold all run for real, one
//! simulated frame at a time.
use super::*;
use gpui::{ScrollDelta, ScrollWheelEvent, TouchPhase, VisualTestContext, point};

fn entry(id: &str, role: MessageRole, text: &str, status: MessageStatus) -> SessionMessageEntry {
    SessionMessageEntry {
        id: id.into(),
        role,
        parts: vec![MessagePart::Text {
            id: format!("{id}#t"),
            text: text.into(),
            agent_text: None,
        }],
        status: Some(status),
        ..crate::test_fixtures::entry()
    }
}

fn user(id: &str) -> SessionMessageEntry {
    entry(id, MessageRole::User, "a question", MessageStatus::Complete)
}

fn reply(id: &str, paragraphs: usize, status: MessageStatus) -> SessionMessageEntry {
    let text = (0..paragraphs)
        .map(|i| format!("Paragraph {i} of a reply with enough words in it to wrap the line."))
        .collect::<Vec<_>>()
        .join("\n\n");
    entry(id, MessageRole::Assistant, &text, status)
}

fn history(turns: usize) -> Vec<SessionMessageEntry> {
    (0..turns)
        .flat_map(|i| {
            [
                user(&format!("u{i}")),
                reply(&format!("a{i}"), 3, MessageStatus::Complete),
            ]
        })
        .collect()
}

struct Rig {
    state: Entity<AppState>,
    transcript: Entity<Transcript>,
    visual: VisualTestContext,
}

impl Rig {
    fn new(cx: &mut gpui::TestAppContext, entries: Vec<SessionMessageEntry>) -> Self {
        let state = cx.update(|cx| {
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
            let state = cx.new(|_| AppState::new());
            state.update(cx, |s, _| {
                s.selected_chat = Some("chat".into());
                s.set_transcript(entries);
            });
            state
        });
        let window = cx.open_window(gpui::size(px(800.0), px(600.0)), |_, cx| {
            Transcript::new(state.clone(), gpui::WeakEntity::new_invalid(), cx)
        });
        let transcript = window.root(cx).unwrap();
        let mut rig = Rig {
            state,
            transcript,
            visual: VisualTestContext::from_window(window.into(), cx),
        };
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.sync(cx);
            t.set_viewport_size(800.0, 600.0, cx);
        });
        rig.frames(30);
        rig
    }

    /// One display-link tick: the frame callbacks (spring / own-turn step),
    /// then the draw that lays their result out.
    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.visual.update(|w, cx| {
                w.simulate_next_frame(cx);
            });
            self.visual.run_until_parked();
            self.visual.update(|w, cx| {
                w.refresh();
                w.draw(cx).clear();
            });
            self.visual.run_until_parked();
        }
    }

    /// Advance `n` 16 ms frames (virtual-clock eased scroll animations) without
    /// sleeping on wall-clock time.
    fn realtime_frames(&mut self, n: usize) {
        let step = Duration::from_millis(16);
        for _ in 0..n {
            self.transcript
                .update(&mut self.visual, |t, _| t.advance_test_clock(step));
            self.visual.executor().advance_clock(step);
            self.frames(1);
        }
    }

    /// Real-time frames until the own-send glide (wall-clock eased) lands the
    /// prompt at its hold.
    fn land_hold(&mut self) {
        for _ in 0..300 {
            let positioned = self.transcript.read_with(&self.visual, |t, _| {
                t.own_turn.as_ref().is_some_and(|a| a.held && a.positioned)
            });
            if positioned {
                self.frames(2);
                return;
            }
            self.realtime_frames(1);
        }
        panic!("the own-send glide never landed");
    }

    fn set(&mut self, entries: Vec<SessionMessageEntry>) {
        self.state.update(&mut self.visual, |s, cx| {
            s.set_transcript(entries);
            cx.notify();
        });
    }

    fn own_send(&mut self, entries: &mut Vec<SessionMessageEntry>, id: &str) {
        entries.push(user(id));
        self.set(entries.clone());
        self.transcript.update(&mut self.visual, |t, cx| {
            t.on_own_send("chat".into(), id.into(), cx)
        });
    }

    /// `dy > 0` scrolls toward older content (away from the bottom).
    fn wheel(&mut self, dy: f32) {
        self.visual.simulate_event(ScrollWheelEvent {
            position: point(px(400.0), px(300.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
            modifiers: Default::default(),
            touch_phase: TouchPhase::Moved,
        });
        self.visual.run_until_parked();
    }

    /// A row crossing the viewport's middle and its top relative to the
    /// viewport — a position layout can't renumber under us the way the
    /// list's summed pixel offset can (rows above measure in lazily).
    fn probe(&mut self) -> Option<(usize, f32)> {
        self.transcript.read_with(&self.visual, |t, _| {
            let vp = t.list.viewport_bounds();
            let mid = f32::from(vp.top()) + f32::from(vp.size.height) / 2.0;
            (0..t.rows.len()).find_map(|ix| {
                let b = t.list.bounds_for_item(ix)?;
                (f32::from(b.bottom()) > mid).then(|| (ix, f32::from(b.top() - vp.top())))
            })
        })
    }

    fn row_top(&mut self, ix: usize) -> Option<f32> {
        self.transcript.read_with(&self.visual, |t, _| {
            let vp = t.list.viewport_bounds();
            t.list
                .bounds_for_item(ix)
                .map(|b| f32::from(b.top() - vp.top()))
        })
    }

    fn at_top(&mut self) -> bool {
        self.transcript.read_with(&self.visual, |t, _| {
            let top = t.list.logical_scroll_top();
            top.item_ix == 0 && f32::from(top.offset_in_item) < 40.0
        })
    }

    fn held(&mut self) -> bool {
        self.transcript.read_with(&self.visual, |t, _| {
            t.own_turn.as_ref().is_some_and(|a| a.held)
        })
    }

    /// Wheel up by `dy` and report how far the content moved down on screen
    /// (`None`: the probed row scrolled out of view — it moved a lot).
    fn wheel_up_moves(&mut self, dy: f32) -> Option<f32> {
        let (ix, before) = self.probe().expect("a visible row");
        self.wheel(dy);
        self.frames(1);
        self.row_top(ix).map(|after| after - before)
    }
}

#[gpui::test]
fn wheel_up_releases_the_hold_while_the_reply_streams(cx: &mut gpui::TestAppContext) {
    let mut entries = history(10);
    let mut rig = Rig::new(cx, entries.clone());
    rig.own_send(&mut entries, "sent");
    rig.land_hold();
    // Each commit grows the reply a frame before the reservation pad shrinks
    // to match — the window a wheel used to be measured against a stale
    // bottom distance and snapped straight back to the hold.
    for paragraphs in 1..=4 {
        let mut live = entries.clone();
        live.push(reply("answer", paragraphs, MessageStatus::Streaming));
        rig.set(live);
        rig.frames(1);
    }
    let moved = rig.wheel_up_moves(30.0);
    assert!(moved.is_none_or(|d| d > 25.0), "content moved {moved:?}");
    assert!(!rig.held());
}

#[gpui::test]
fn a_slow_trackpad_drag_releases_the_hold(cx: &mut gpui::TestAppContext) {
    let mut entries = history(10);
    let mut rig = Rig::new(cx, entries.clone());
    rig.own_send(&mut entries, "sent");
    entries.push(reply("answer", 2, MessageStatus::Complete));
    rig.set(entries.clone());
    rig.land_hold();
    // Sub-pixel deltas: each one alone is below any size threshold.
    let (ix, before) = rig.probe().unwrap();
    for _ in 0..40 {
        rig.wheel(0.5);
        rig.frames(1);
    }
    let after = rig.row_top(ix).unwrap();
    assert!(after > before + 15.0, "{before} -> {after}");
    assert!(!rig.held());
}

#[gpui::test]
fn wheel_down_at_the_hold_is_a_hard_stop(cx: &mut gpui::TestAppContext) {
    let mut entries = history(10);
    let mut rig = Rig::new(cx, entries.clone());
    rig.own_send(&mut entries, "sent");
    entries.push(reply("answer", 2, MessageStatus::Complete));
    rig.set(entries.clone());
    rig.land_hold();
    let (ix, before) = rig.probe().unwrap();
    for _ in 0..5 {
        rig.wheel(-40.0);
        rig.frames(1);
    }
    let after = rig.row_top(ix).unwrap();
    assert!((after - before).abs() <= 1.0, "{before} -> {after}");
    assert!(rig.held());
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Random interleavings of sends, streaming commits, completions, frames,
/// small wheels, chrome resizes and jumps, probed with 30px wheel-ups that
/// must move the content. Returns the op log tail when three probes in a row
/// leave it where it was.
fn wedges(cx: &mut gpui::TestAppContext, seed: u64) -> Option<String> {
    let mut rng = Rng(seed);
    let mut entries = history(6 + rng.below(10) as usize);
    let mut rig = Rig::new(cx, entries.clone());
    let mut log = Vec::new();
    let mut turn = 0;
    let mut streaming: Option<(String, usize)> = None;
    let mut stuck = 0;
    for step in 0..400 {
        match rng.below(14) {
            0 if streaming.is_none() => {
                turn += 1;
                let id = format!("un{turn}");
                if rng.below(2) == 0 {
                    rig.own_send(&mut entries, &id);
                    log.push(format!("{step}: own send"));
                } else {
                    entries.push(user(&id));
                    rig.set(entries.clone());
                    log.push(format!("{step}: remote send"));
                }
                streaming = Some((format!("an{turn}"), 0));
            }
            1 | 2 => {
                if let Some((id, n)) = streaming.as_mut() {
                    *n += 1 + rng.below(3) as usize;
                    let mut live = entries.clone();
                    live.push(reply(id, *n, MessageStatus::Streaming));
                    rig.set(live);
                    log.push(format!("{step}: stream {n}"));
                }
            }
            3 => {
                if let Some((id, n)) = streaming.take() {
                    entries.push(reply(&id, n.max(1), MessageStatus::Complete));
                    rig.set(entries.clone());
                    log.push(format!("{step}: complete"));
                }
            }
            4..=6 => {
                let n = 1 + rng.below(6) as usize;
                rig.frames(n);
                log.push(format!("{step}: frames {n}"));
            }
            7 => {
                let dy = -(1.0 + rng.below(80) as f32);
                rig.wheel(dy);
                log.push(format!("{step}: wheel {dy}"));
            }
            8 => {
                let dy = 0.3 + rng.below(40) as f32 / 10.0;
                rig.wheel(dy);
                log.push(format!("{step}: wheel {dy}"));
            }
            9 => {
                let clearance = if rng.below(2) == 0 { 120.0 } else { 180.0 };
                rig.transcript.update(&mut rig.visual, |t, cx| {
                    t.set_bottom_clearance(clearance, cx)
                });
                log.push(format!("{step}: clearance {clearance}"));
            }
            10 => {
                rig.transcript
                    .update(&mut rig.visual, |t, cx| t.jump_to_bottom(cx));
                log.push(format!("{step}: jump"));
            }
            _ => {
                rig.frames(1);
                if rig.probe().is_none() {
                    continue;
                }
                let at_top = rig.at_top();
                let moved = rig.wheel_up_moves(30.0);
                log.push(format!("{step}: probe wheel 30 moved {moved:?}"));
                if !at_top && moved.is_some_and(|d| d <= 5.0) {
                    stuck += 1;
                    if stuck == 3 {
                        let tail = log[log.len().saturating_sub(30)..].join("\n");
                        return Some(format!("seed {seed} wedged:\n{tail}"));
                    }
                } else {
                    stuck = 0;
                }
            }
        }
    }
    None
}

#[gpui::test]
fn interleaved_input_never_wedges_the_wheel(cx: &mut gpui::TestAppContext) {
    // Seeds that wedged the distance-baseline escape, plus a few fresh ones.
    // Run the core regression seeds by default; run the full 10-seed sweep when
    // `CYPHER_STRESS_TESTS=1` is set.
    const DEFAULT_SEEDS: &[u64] = &[79191, 316761, 1053228];
    const STRESS_SEEDS: &[u64] = &[
        79191, 316761, 340518, 736468, 855253, 1053228, 1148256, 1, 2, 3,
    ];
    let seeds =
        if std::env::var_os("CYPHER_STRESS_TESTS").is_some_and(|v| !v.is_empty() && v != "0") {
            STRESS_SEEDS
        } else {
            DEFAULT_SEEDS
        };
    for &seed in seeds {
        if let Some(report) = wedges(cx, seed) {
            panic!("{report}");
        }
    }
}

impl Rig {
    /// A click in the chat history: gives the transcript keyboard focus.
    fn click_history(&mut self) {
        self.visual
            .simulate_click(point(px(400.0), px(300.0)), gpui::Modifiers::none());
        self.frames(1);
    }

    fn press(&mut self, keys: &str) {
        self.visual.simulate_keystrokes(keys);
        self.frames(2);
    }

    /// `n` of the `u{n}` prompt resting at the viewport top, if one is.
    fn prompt_at_top(&mut self) -> Option<usize> {
        self.transcript.read_with(&self.visual, |t, _| {
            let top = t.list.logical_scroll_top();
            let row = t.rows.get(top.item_ix)?;
            if row.role != MessageRole::User || f32::from(top.offset_in_item) >= 1.0 {
                return None;
            }
            row.id.strip_prefix('u')?.parse().ok()
        })
    }
}

/// Arrow-key tests snap (reduced motion) and need the transcript keymap.
fn arrow_rig(cx: &mut gpui::TestAppContext) -> Rig {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        init(cx);
    });
    let mut rig = Rig::new(cx, history(10));
    rig.click_history();
    let focused = rig
        .visual
        .update(|window, cx| rig.transcript.read(cx).focus.is_focused(window));
    assert!(focused, "a click in the chat history focuses it");
    rig
}

#[gpui::test]
fn arrow_keys_step_between_prompts(cx: &mut gpui::TestAppContext) {
    let mut rig = arrow_rig(cx);
    // From the live bottom, ↑ lands the nearest prompt above the top…
    rig.press("up");
    let start = rig.prompt_at_top().expect("↑ lands a prompt at the top");
    // The newest prompts are on screen below the top, so it is an older one.
    assert!((1..9).contains(&start), "landed on u{start}");
    // …then walks back one prompt per press, holding at the first.
    for expected in (0..start).rev() {
        rig.press("up");
        assert_eq!(rig.prompt_at_top(), Some(expected));
    }
    rig.press("up");
    assert_eq!(rig.prompt_at_top(), Some(0), "↑ on the first prompt stays");
    // ↓ walks forward again, one prompt per press.
    for expected in 1..=start {
        rig.press("down");
        assert_eq!(rig.prompt_at_top(), Some(expected));
    }
}

#[gpui::test]
fn held_arrow_keeps_stepping_mid_glide(cx: &mut gpui::TestAppContext) {
    cx.update(init);
    let mut rig = Rig::new(cx, history(10));
    rig.click_history();
    let nav_target = |rig: &mut Rig| {
        rig.transcript.read_with(&rig.visual, |t, _| {
            let (row, _) = t.prompt_nav?;
            t.rows[row].id.strip_prefix('u')?.parse::<usize>().ok()
        })
    };
    // Key-repeat: the second press lands before the first glide does, and
    // steps on from its target instead of re-aiming at the same prompt.
    rig.visual.simulate_keystrokes("up");
    let first = nav_target(&mut rig).expect("↑ starts a glide");
    rig.visual.simulate_keystrokes("up");
    assert_eq!(nav_target(&mut rig), Some(first - 1));
    for _ in 0..90 {
        if rig.prompt_at_top() == Some(first - 1) {
            return;
        }
        rig.realtime_frames(1);
    }
    panic!("the glide never landed u{}", first - 1);
}

#[gpui::test]
fn arrow_down_past_the_last_prompt_returns_to_the_bottom(cx: &mut gpui::TestAppContext) {
    let mut rig = arrow_rig(cx);
    rig.press("up");
    rig.press("up");
    assert!(rig.prompt_at_top().is_some());
    let pinned = |rig: &mut Rig| rig.transcript.read_with(&rig.visual, |t, _| t.is_pinned());
    assert!(
        !pinned(&mut rig),
        "stepping to a prompt releases the bottom pin"
    );
    for _ in 0..12 {
        rig.press("down");
    }
    rig.frames(30);
    assert!(
        pinned(&mut rig),
        "↓ past the last prompt re-pins the bottom"
    );
    let distance = rig
        .transcript
        .read_with(&rig.visual, |t, _| t.distance_from_bottom());
    assert!(
        distance <= AT_BOTTOM_PX,
        "back at the bottom, {distance}px off"
    );
}

/// Wheel down until the list glues to its end or the last row is on screen;
/// panics if the view stops moving first.
fn wheel_down_to_the_end(rig: &mut Rig) {
    let mut last = None;
    let mut still = 0;
    for _ in 0..500 {
        let (top, rows) = rig.transcript.read_with(&rig.visual, |t, _| {
            (t.list.logical_scroll_top(), t.rows.len())
        });
        if top.item_ix >= rows || rig.row_top(rows - 1).is_some_and(|top| top < 600.0) {
            return;
        }
        let at = (top.item_ix, f32::from(top.offset_in_item).round() as i32);
        still = if last == Some(at) { still + 1 } else { 0 };
        assert!(still < 5, "wheel-down stopped at {at:?} of {rows} rows");
        last = Some(at);
        rig.wheel(-120.0);
        rig.frames(1);
    }
    panic!("never reached the end");
}

#[gpui::test]
fn a_reply_that_lands_past_the_measured_window_releases_the_hold(cx: &mut gpui::TestAppContext) {
    // A remote session's reply syncs in batches: it can grow past viewport +
    // overdraw between two frames, so the reservation never sees its last
    // row measured — the hold used to outlive the reply and wheel-down
    // stopped dead at the prompt.
    for chunks in [&[80][..], &[2, 40, 80]] {
        let mut entries = history(10);
        let mut rig = Rig::new(cx, entries.clone());
        rig.own_send(&mut entries, "sent");
        rig.land_hold();
        let (ix, before) = rig.probe().unwrap();
        for &paragraphs in chunks {
            let mut live = entries.clone();
            live.push(reply("answer", paragraphs, MessageStatus::Streaming));
            rig.set(live);
            rig.frames(3);
        }
        entries.push(reply("answer", 80, MessageStatus::Complete));
        rig.set(entries);
        rig.frames(5);
        assert!(
            rig.transcript
                .read_with(&rig.visual, |t, _| t.own_turn.is_none())
        );
        // Released in place: the prompt stays where it was read.
        assert_eq!(rig.row_top(ix).map(f32::round), Some(before.round()));
        wheel_down_to_the_end(&mut rig);
    }
}

impl Rig {
    /// Rows whose bounds overlap the part of the viewport above the bottom
    /// clearance (what the composer and its card leave visible).
    fn visible_above_clearance(&mut self, clearance: f32) -> Vec<String> {
        self.transcript.read_with(&self.visual, |t, _| {
            let vp = t.list.viewport_bounds();
            let top = f32::from(vp.top());
            let bottom = f32::from(vp.bottom()) - clearance;
            (0..t.rows.len())
                .filter(|&ix| {
                    t.list.bounds_for_item(ix).is_some_and(|b| {
                        f32::from(b.bottom()) > top + 1.0 && f32::from(b.top()) < bottom - 1.0
                    })
                })
                .map(|ix| t.rows[ix].id.to_string())
                .collect()
        })
    }
}

/// Audit A20 probe: a pending card (a tall bottom clearance) arriving while
/// the own-send hold owns the view must leave the prompt (or history) above
/// it, never only the reservation's empty runway.
#[gpui::test]
fn a_tall_card_under_a_held_prompt_leaves_the_history_visible(cx: &mut gpui::TestAppContext) {
    for (land_first, clearance) in [(true, 420.0), (false, 420.0), (true, 520.0), (false, 520.0)] {
        let mut entries = history(6);
        let mut rig = Rig::new(cx, entries.clone());
        rig.own_send(&mut entries, "sent");
        if land_first {
            rig.land_hold();
        } else {
            rig.frames(1);
        }
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.set_bottom_clearance(clearance, cx)
        });
        rig.frames(40);
        let visible = rig.visible_above_clearance(clearance);
        assert!(
            !visible.is_empty(),
            "blank above a {clearance}px card (landed first: {land_first})"
        );
    }
}

/// Audit A20 probe, the audit's own shape: a short chat (one earlier turn)
/// the view switches to, a send, then the card.
#[gpui::test]
fn a_tall_card_after_switching_to_a_short_chat_leaves_the_prompt_visible(
    cx: &mut gpui::TestAppContext,
) {
    // 520 px of a 600 px window leaves 80 px: there the view shows the
    // earlier turn rather than the prompt (not blank; noted in the audit
    // report, A20), so it is not pinned here.
    for clearance in [300.0, 420.0] {
        let mut rig = Rig::new(cx, history(8));
        let mut entries = history(1);
        rig.state.update(&mut rig.visual, |s, cx| {
            s.selected_chat = Some("other".into());
            s.set_transcript(entries.clone());
            cx.notify();
        });
        rig.frames(3);
        entries.push(user("sent"));
        rig.set(entries.clone());
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.on_own_send("other".into(), "sent".into(), cx)
        });
        rig.frames(2);
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.set_bottom_clearance(clearance, cx)
        });
        rig.frames(40);
        let visible = rig.visible_above_clearance(clearance);
        assert!(
            visible.iter().any(|id| id.starts_with("sent")),
            "the prompt is not above a {clearance}px card: visible {visible:?}"
        );
    }
}

/// A20 (round 7): a card that appears under a reservation moves its height
/// from the reservation's runway into the bottom clearance, so the content's
/// end stays where it was. Before, the clearance grew the last row's pad
/// while the runway's shrink floor (the view sat at the end) kept the
/// runway, so the end moved down by the card's height and a view that
/// followed the end (a fresh tab's, pinned to the bottom) was parked in
/// blank runway with the history and the prompt above it.
#[gpui::test]
fn a_card_under_a_reservation_leaves_the_content_end_in_place(cx: &mut gpui::TestAppContext) {
    for (land_first, clearance) in [(true, 300.0), (false, 300.0), (true, 160.0)] {
        let mut entries = history(6);
        let mut rig = Rig::new(cx, entries.clone());
        rig.own_send(&mut entries, "sent");
        if land_first {
            rig.land_hold();
        } else {
            rig.frames(3);
        }
        let end = |rig: &mut Rig| {
            rig.transcript.read_with(&rig.visual, |t, _| {
                let runway = t.own_turn.as_ref().map_or(0.0, |a| a.runway);
                (
                    f32::from(t.list.max_offset_for_scrollbar().y),
                    runway,
                    t.own_turn.is_some(),
                )
            })
        };
        let (before, runway_before, reserved) = end(&mut rig);
        assert!(
            reserved && runway_before > clearance,
            "a reservation to give from"
        );
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.set_bottom_clearance(clearance, cx)
        });
        rig.frames(6);
        let (after, runway_after, _) = end(&mut rig);
        assert!(
            (after - before).abs() <= 2.0,
            "the end moved {}px under a {clearance}px card (landed first: {land_first}; runway {runway_before} -> {runway_after})",
            after - before
        );
        // And back when the card goes: the runway takes the room again.
        rig.transcript
            .update(&mut rig.visual, |t, cx| t.set_bottom_clearance(0.0, cx));
        rig.frames(6);
        let (back, _, _) = end(&mut rig);
        assert!(
            (back - before).abs() <= 2.0,
            "the end moved {}px when the card left",
            back - before
        );
    }
}

/// A20 probe (round 7): the tab's column changes size between the send and
/// the card (a freshly focused tab's first layouts, a window that came up
/// at another size). The prompt must stay above the card.
#[gpui::test]
fn a_card_after_the_column_resized_under_a_held_prompt_leaves_it_visible(
    cx: &mut gpui::TestAppContext,
) {
    for (height, clearance) in [(700.0, 300.0), (500.0, 300.0), (760.0, 420.0)] {
        let mut entries = history(6);
        let mut rig = Rig::new(cx, entries.clone());
        rig.own_send(&mut entries, "sent");
        rig.frames(1);
        rig.visual
            .simulate_resize(gpui::size(px(800.0), px(height)));
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.set_viewport_size(800.0, height, cx)
        });
        rig.land_hold();
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.set_bottom_clearance(clearance, cx)
        });
        rig.realtime_frames(30);
        let visible = rig.visible_above_clearance(clearance);
        assert!(
            visible.iter().any(|id| id.starts_with("sent")),
            "the prompt is not above a {clearance}px card in a {height}px column: visible {visible:?}"
        );
    }
}

/// A20 probe (round 7): the hold released with its runway kept (rail
/// navigation, a focus that scrolls), the view sent back to the bottom,
/// then the card.
#[gpui::test]
fn a_card_under_a_released_reservation_at_the_bottom_leaves_content_visible(
    cx: &mut gpui::TestAppContext,
) {
    for clearance in [300.0, 420.0] {
        let mut entries = history(6);
        let mut rig = Rig::new(cx, entries.clone());
        rig.own_send(&mut entries, "sent");
        rig.land_hold();
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.set_scroll_task(gpui::Task::ready(()));
            t.jump_to_bottom(cx);
        });
        rig.realtime_frames(30);
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.set_bottom_clearance(clearance, cx)
        });
        rig.realtime_frames(30);
        let visible = rig.visible_above_clearance(clearance);
        assert!(
            visible.iter().any(|id| id.starts_with("sent")),
            "the prompt is not above a {clearance}px card: visible {visible:?}"
        );
    }
}

/// A20 probe (leftover audit, 2026-12-14): the one shape the earlier probes
/// left out. A freshly created tab's transcript gets the send (and its
/// own-turn hold) BEFORE its first column size, so that first
/// [`Transcript::set_viewport_size`] takes the early return and never re-kicks
/// the hold; then the card comes. The prompt must stay above the card.
#[gpui::test]
fn a_card_under_a_hold_armed_before_the_first_column_size_leaves_the_prompt_visible(
    cx: &mut gpui::TestAppContext,
) {
    for (first_height, clearance) in [(600.0, 300.0), (600.0, 420.0), (480.0, 300.0)] {
        let mut entries = history(6);
        let state = cx.update(|cx| {
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
            let state = cx.new(|_| AppState::new());
            state.update(cx, |s, _| {
                s.selected_chat = Some("chat".into());
                s.set_transcript(entries.clone());
            });
            state
        });
        let window = cx.open_window(gpui::size(px(800.0), px(600.0)), |_, cx| {
            Transcript::new(state.clone(), gpui::WeakEntity::new_invalid(), cx)
        });
        let transcript = window.root(cx).unwrap();
        let mut rig = Rig {
            state,
            transcript,
            visual: VisualTestContext::from_window(window.into(), cx),
        };
        rig.transcript.update(&mut rig.visual, |t, cx| t.sync(cx));
        // The send lands before the tab's column was ever measured.
        rig.own_send(&mut entries, "sent");
        rig.frames(1);
        rig.transcript.update(&mut rig.visual, |t, cx| {
            assert!(t.viewport_size.is_none(), "no column size yet");
            t.set_viewport_size(800.0, first_height, cx)
        });
        rig.realtime_frames(30);
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.set_bottom_clearance(clearance, cx)
        });
        rig.realtime_frames(30);
        let visible = rig.visible_above_clearance(clearance);
        assert!(
            visible.iter().any(|id| id.starts_with("sent")),
            "the prompt is not above a {clearance}px card after a first column of {first_height}px: visible {visible:?}"
        );
    }
}
