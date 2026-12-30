//! Settings → Agents → Goals (docs/design/commands.md §3.1, §3.6).
//!
//! Device-scoped like the system prompt: the selected device's goal limits
//! (`Get/SetGoalSettings`), which every chat's `/goal` on it follows — the
//! automatic responses before a safety pause, the same tool-free answer
//! before a no-progress pause, and whether a provider's usage limit waits
//! and retries. pi-goal's defaults (25, 3, off); a host that ran pi-goal
//! starts from its `pi-goal.json`. Each choice saves at once.

use cypher_rpc::methods;
use gpui::{
    Context, Entity, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use serde::{Deserialize, Serialize};

use super::device_target::DeviceTarget;
use super::widgets;
use crate::{kit::popover::Loadable, kit::theme::Theme, state::AppState};

/// The engine's `GoalSettings` (`crates/engine/src/goal.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalLimits {
    pub automatic_turns: Option<u32>,
    pub no_progress_turns: Option<u32>,
    pub retry_usage_limits: bool,
}

/// The choices each limit offers (`None`: Unlimited).
pub const AUTOMATIC_CHOICES: [Option<u32>; 5] = [Some(10), Some(25), Some(50), Some(100), None];
pub const NO_PROGRESS_CHOICES: [Option<u32>; 4] = [Some(2), Some(3), Some(5), None];

pub fn limit_label(limit: Option<u32>) -> SharedString {
    limit.map_or("Unlimited".into(), |n| n.to_string().into())
}

/// One limit's row: its chips, and how a pick changes the limits.
struct ChoiceRow {
    id: &'static str,
    title: &'static str,
    caption: &'static str,
    choices: &'static [Option<u32>],
    current: Option<u32>,
    apply: fn(&mut GoalLimits, Option<u32>),
}

pub struct GoalsControl {
    state: Entity<AppState>,
    target: Entity<DeviceTarget>,
    generation: u64,
    limits: Loadable<GoalLimits>,
    busy: bool,
    error: Option<String>,
    task: Option<Task<()>>,
    bare: bool,
    _target_observer: Subscription,
}

impl GoalsControl {
    pub fn new_embedded(
        state: Entity<AppState>,
        target: Entity<DeviceTarget>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(state, target, true, cx)
    }

    fn build(
        state: Entity<AppState>,
        target: Entity<DeviceTarget>,
        bare: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let generation = target.read(cx).generation();
        let target_observer = cx.observe(&target, |page: &mut Self, target, cx| {
            let generation = target.read(cx).generation();
            if generation != page.generation {
                page.generation = generation;
                page.limits = Loadable::Idle;
                page.busy = false;
                page.error = None;
                page.task = None;
                page.call(None, cx);
            }
            cx.notify();
        });
        let mut page = Self {
            state,
            target,
            generation,
            limits: Loadable::Idle,
            busy: false,
            error: None,
            task: None,
            bare,
            _target_observer: target_observer,
        };
        page.call(None, cx);
        page
    }

    pub fn summary_badge(&self) -> (SharedString, bool) {
        match &self.limits {
            Loadable::Ready(limits) => {
                let turns = match limits.automatic_turns {
                    Some(n) => format!("{n} turns"),
                    None => "Unlimited".into(),
                };
                let label = if limits.retry_usage_limits {
                    format!("{turns} · Retry on")
                } else {
                    turns
                };
                (label.into(), limits.retry_usage_limits)
            }
            Loadable::Error(_) => ("Error".into(), false),
            _ => ("Loading…".into(), false),
        }
    }

    /// Load the limits (`save: None`) or save new ones.
    fn call(&mut self, save: Option<GoalLimits>, cx: &mut Context<Self>) {
        let Ok(ticket) = self.target.read(cx).ticket(cx) else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        if save.is_none() {
            self.limits = Loadable::Loading;
        }
        self.busy = save.is_some();
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = match save {
                None => {
                    engine
                        .client()
                        .call(
                            methods::GET_GOAL_SETTINGS,
                            ticket.params(serde_json::json!({})),
                        )
                        .await
                }
                Some(limits) => {
                    engine
                        .client()
                        .call(
                            methods::SET_GOAL_SETTINGS,
                            ticket.params(serde_json::to_value(limits).unwrap_or_default()),
                        )
                        .await
                }
            };
            this.update(cx, |page, cx| {
                if !page.target.read(cx).matches(&ticket) {
                    return;
                }
                page.busy = false;
                match result.map(serde_json::from_value::<GoalLimits>) {
                    Ok(Ok(limits)) => page.limits = Loadable::Ready(limits),
                    Ok(Err(error)) => page.error = Some(error.to_string()),
                    // A host from before goals moved into Cypher has no limits to show.
                    Err(error) if save.is_none() => {
                        page.limits = Loadable::Error(format!("{}: {error}", ticket.label))
                    }
                    Err(error) => page.error = Some(format!("{}: {error}", ticket.label)),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn set(&mut self, change: impl FnOnce(&mut GoalLimits), cx: &mut Context<Self>) {
        if self.busy || !self.target.read(cx).can_write(cx) {
            return;
        }
        let Loadable::Ready(mut limits) = self.limits.clone() else {
            return;
        };
        change(&mut limits);
        self.limits = Loadable::Ready(limits);
        self.call(Some(limits), cx);
    }

    fn choice_row(&self, theme: &Theme, row: ChoiceRow, cx: &mut Context<Self>) -> gpui::Div {
        let ChoiceRow {
            id,
            title,
            caption,
            choices,
            current,
            apply,
        } = row;
        let mut chips = div().flex().flex_wrap().gap(px(6.0));
        for (index, choice) in choices.iter().copied().enumerate() {
            let on = choice == current;
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("{id}-{index}")))
                    .rounded(px(7.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .text_size(px(12.0))
                    .border_1()
                    .border_color(if on { theme.text } else { theme.border })
                    .text_color(if on { theme.text } else { theme.text_muted })
                    .cursor_pointer()
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.set(|limits| apply(limits, choice), cx)
                    }))
                    .child(limit_label(choice)),
            );
        }
        div()
            .px(px(20.0))
            .py(px(14.0))
            .border_t_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(widgets::row_title(theme, title))
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(16.0))
                    .text_color(theme.text_muted)
                    .child(caption),
            )
            .child(chips)
    }
}

impl Render for GoalsControl {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let Loadable::Ready(limits) = self.limits.clone() else {
            let loading = div()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(match &self.limits {
                    Loadable::Error(error) => SharedString::from(error.clone()),
                    _ => "Loading the goal limits…".into(),
                });
            if self.bare {
                return div()
                    .border_t_1()
                    .border_color(theme.border)
                    .px(px(20.0))
                    .py(px(16.0))
                    .child(loading)
                    .into_any_element();
            }
            return widgets::section_card(&theme)
                .mt(px(24.0))
                .p(px(16.0))
                .child(loading)
                .into_any_element();
        };
        let retry = limits.retry_usage_limits;
        let rows = div()
            .flex()
            .flex_col()
            .child(self.choice_row(
                &theme,
                ChoiceRow {
                    id: "goal-automatic",
                    title: "Automatic responses",
                    caption: "A goal pauses after this many model responses it started itself; resuming starts the count again.",
                    choices: &AUTOMATIC_CHOICES,
                    current: limits.automatic_turns,
                    apply: |limits, choice| limits.automatic_turns = choice,
                },
                cx,
            ))
            .child(self.choice_row(
                &theme,
                ChoiceRow {
                    id: "goal-no-progress",
                    title: "Same answer, no tools",
                    caption: "A goal pauses when its turns end this many times in a row with the same text and no tool call.",
                    choices: &NO_PROGRESS_CHOICES,
                    current: limits.no_progress_turns,
                    apply: |limits, choice| limits.no_progress_turns = choice,
                },
                cx,
            ))
            .child(
                div()
                    .id("goal-retry-usage")
                    .px(px(20.0))
                    .py(px(14.0))
                    .border_t_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .cursor_pointer()
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.set(|limits| limits.retry_usage_limits = !retry, cx)
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(widgets::row_title(&theme, "Retry after a usage limit"))
                            .child(
                                div()
                                    .mt(px(3.0))
                                    .text_size(px(11.5))
                                    .text_color(theme.text_muted)
                                    .child(
                                        "Wait 15 minutes and continue, instead of stopping the goal.",
                                    ),
                            ),
                    )
                    .child(widgets::toggle_switch(&theme, retry)),
            )
            .when(self.busy, |el| {
                el.child(
                    div()
                        .px(px(20.0))
                        .pb(px(10.0))
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child("Saving…"),
                )
            })
            .children(self.error.clone().map(|error| {
                div()
                    .px(px(20.0))
                    .pb(px(14.0))
                    .child(widgets::error_strip(&theme, error))
            }));
        if self.bare {
            return rows.into_any_element();
        }
        widgets::section_card(&theme)
            .mt(px(24.0))
            .child(
                div()
                    .px(px(20.0))
                    .py(px(18.0))
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(widgets::row_tile(&theme, crate::kit::icons::FLAG))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(widgets::row_title(&theme, "Goals"))
                            .child(
                                div()
                                    .mt(px(3.0))
                                    .text_size(px(12.0))
                                    .text_color(theme.text_muted)
                                    .child("When a chat\u{2019}s /goal pauses on its own, on this device"),
                            ),
                    ),
            )
            .child(rows)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_decode_the_engines_json_and_label_unlimited() {
        let limits: GoalLimits = serde_json::from_value(serde_json::json!({
            "automaticTurns": 25, "noProgressTurns": null, "retryUsageLimits": false
        }))
        .unwrap();
        assert_eq!(limits.automatic_turns, Some(25));
        assert_eq!(limits.no_progress_turns, None);
        assert_eq!(limit_label(None).as_ref(), "Unlimited");
        assert_eq!(
            serde_json::to_value(limits).unwrap(),
            serde_json::json!({"automaticTurns": 25, "noProgressTurns": null, "retryUsageLimits": false})
        );
        // pi-goal's defaults are offered.
        assert!(AUTOMATIC_CHOICES.contains(&Some(25)));
        assert!(NO_PROGRESS_CHOICES.contains(&Some(3)));
    }
}
