//! Settings → Behavior: the 5 host-scoped agent behavior controls presented as
//! collapsible summary cards (default collapsed, live status badge on each
//! header, click to expand/collapse, deep-linkable via `expand(card)`).

use std::collections::HashSet;

use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};

use super::context_recovery::ContextRecoveryControl;
use super::device_target::DeviceTarget;
use super::goals::GoalsControl;
use super::nav_model::BehaviorCard;
use super::system_prompt::SystemPromptControl;
use super::titles::TitlesPage;
use super::translation::TranslationControl;
use crate::kit::icons;
use crate::kit::theme::{Theme, ink};
use crate::settings::widgets;
use crate::state::AppState;

pub struct BehaviorPage {
    target: Entity<DeviceTarget>,
    system_prompt: Entity<SystemPromptControl>,
    titles: Entity<TitlesPage>,
    translation: Entity<TranslationControl>,
    goals: Entity<GoalsControl>,
    recovery: Entity<ContextRecoveryControl>,
    expanded: HashSet<BehaviorCard>,
    _observers: Vec<Subscription>,
}

impl BehaviorPage {
    pub fn new(
        state: Entity<AppState>,
        target: Entity<DeviceTarget>,
        cx: &mut Context<Self>,
    ) -> Self {
        let system_prompt =
            cx.new(|cx| SystemPromptControl::new_embedded(state.clone(), target.clone(), cx));
        let titles = cx.new(|cx| TitlesPage::new_embedded(state.clone(), target.clone(), cx));
        let translation =
            cx.new(|cx| TranslationControl::new_embedded(state.clone(), target.clone(), cx));
        let goals = cx.new(|cx| GoalsControl::new_embedded(state.clone(), target.clone(), cx));
        let recovery =
            cx.new(|cx| ContextRecoveryControl::new_embedded(state.clone(), target.clone(), cx));
        // Observe the host selector and every child control so collapsed header
        // badges refresh live as soon as RPC loads or saves settle.
        let observers = vec![
            cx.observe(&target, |_, _, cx| cx.notify()),
            cx.observe(&system_prompt, |_, _, cx| cx.notify()),
            cx.observe(&titles, |_, _, cx| cx.notify()),
            cx.observe(&translation, |_, _, cx| cx.notify()),
            cx.observe(&goals, |_, _, cx| cx.notify()),
            cx.observe(&recovery, |_, _, cx| cx.notify()),
        ];
        Self {
            target,
            system_prompt,
            titles,
            translation,
            goals,
            recovery,
            expanded: HashSet::new(),
            _observers: observers,
        }
    }

    /// Expand a specific Behavior card (used by `settings/titles` and search jumps).
    pub fn expand(&mut self, card: BehaviorCard, cx: &mut Context<Self>) {
        if self.expanded.insert(card) {
            cx.notify();
        }
    }

    pub fn toggle(&mut self, card: BehaviorCard, cx: &mut Context<Self>) {
        if !self.expanded.remove(&card) {
            self.expanded.insert(card);
        }
        cx.notify();
    }

    pub fn is_expanded(&self, card: BehaviorCard) -> bool {
        self.expanded.contains(&card)
    }

    fn card_meta(card: BehaviorCard) -> (&'static str, &'static str, &'static str, &'static str) {
        match card {
            BehaviorCard::SystemPrompt => (
                "behavior-card-system-prompt",
                icons::DOCUMENT,
                "System prompt",
                "Instructions appended to every chat on this host",
            ),
            BehaviorCard::Titles => (
                "behavior-card-titles",
                icons::TUNING,
                "Automatic titles & progress",
                "Model that names new sessions and estimates progress on long turns",
            ),
            BehaviorCard::Translation => (
                "behavior-card-translation",
                icons::GLOBAL,
                "Message translation",
                "Translate prompts and answers automatically for selected models",
            ),
            BehaviorCard::Goals => (
                "behavior-card-goals",
                icons::FLAG,
                "Goals & usage-limit retries",
                "Pause limits and usage-limit retries for /goal on this host",
            ),
            BehaviorCard::ContextRecovery => (
                "behavior-card-context-recovery",
                icons::RESTART,
                "Context recovery",
                "Summarize and restart failed turns when trigger phrases match",
            ),
        }
    }

    fn summary_badge(&self, card: BehaviorCard, cx: &gpui::App) -> (SharedString, bool) {
        match card {
            BehaviorCard::SystemPrompt => self.system_prompt.read(cx).summary_badge(),
            BehaviorCard::Titles => self.titles.read(cx).summary_badge(),
            BehaviorCard::Translation => self.translation.read(cx).summary_badge(),
            BehaviorCard::Goals => self.goals.read(cx).summary_badge(),
            BehaviorCard::ContextRecovery => self.recovery.read(cx).summary_badge(),
        }
    }

    fn card_body(&self, card: BehaviorCard) -> AnyElement {
        match card {
            BehaviorCard::SystemPrompt => self.system_prompt.clone().into_any_element(),
            BehaviorCard::Titles => self.titles.clone().into_any_element(),
            BehaviorCard::Translation => self.translation.clone().into_any_element(),
            BehaviorCard::Goals => self.goals.clone().into_any_element(),
            BehaviorCard::ContextRecovery => self.recovery.clone().into_any_element(),
        }
    }

    fn render_card(&self, card: BehaviorCard, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (id, glyph, title, subtitle) = Self::card_meta(card);
        let open = self.is_expanded(card);
        let (badge_label, active) = self.summary_badge(card, cx);
        let badge = if active {
            widgets::badge_active(theme, badge_label)
        } else {
            widgets::badge(theme, badge_label)
        };
        let header = div()
            .id(id)
            .debug_selector(move || id.to_string())
            .role(gpui::Role::Button)
            .aria_label(title)
            .tab_index(0)
            .px(px(20.0))
            .py(px(16.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .cursor_pointer()
            .hover(|s| s.bg(ink(0.015)))
            .on_click(cx.listener(move |page, _, _, cx| page.toggle(card, cx)))
            .child(widgets::row_tile(theme, glyph))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(widgets::row_title(theme, title))
                    .child(
                        div()
                            .mt(px(3.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(subtitle),
                    ),
            )
            .child(badge)
            .child(
                icons::icon(if open {
                    icons::ALT_ARROW_DOWN
                } else {
                    icons::ALT_ARROW_RIGHT
                })
                .size(px(14.0))
                .text_color(theme.text_muted),
            );
        widgets::section_card(theme)
            .mt(px(12.0))
            .child(header)
            .when(open, |el| el.child(self.card_body(card)))
            .into_any_element()
    }
}

impl Render for BehaviorPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let cards = BehaviorCard::ALL
            .into_iter()
            .map(|card| self.render_card(card, &theme, cx))
            .collect::<Vec<_>>();
        div()
            .id("behavior-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                widgets::page_column()
                    .child(widgets::page_header(&theme, "Behavior", None))
                    .child(
                        widgets::page_subtitle(
                            &theme,
                            "Customize how chats run on this host. Expand a card to inspect or change its settings.",
                        )
                        .max_w(px(580.0))
                        .line_height(px(20.0)),
                    )
                    .when_some(self.target.read(cx).unavailable(cx), |el, error| {
                        el.child(widgets::warning_strip(&theme, error))
                    })
                    .child(div().mt(px(12.0)).flex().flex_col().children(cards)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn behavior_cards_default_collapsed_and_expand_on_demand(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let (state, target) = cx.update(|cx| {
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
            crate::widgets::text_input::init(cx);
            let state = cx.new(|_| AppState::new());
            let target = cx.new(|cx| DeviceTarget::new(state.clone(), cx));
            (state, target)
        });
        let page = cx.update(|cx| cx.new(|cx| BehaviorPage::new(state, target, cx)));

        cx.update(|cx| {
            let p = page.read(cx);
            for card in BehaviorCard::ALL {
                assert!(!p.is_expanded(card), "{card:?} should start collapsed");
            }
        });

        page.update(cx, |p, cx| p.expand(BehaviorCard::Titles, cx));
        cx.update(|cx| {
            let p = page.read(cx);
            assert!(p.is_expanded(BehaviorCard::Titles));
            assert!(!p.is_expanded(BehaviorCard::SystemPrompt));
        });

        page.update(cx, |p, cx| p.toggle(BehaviorCard::Titles, cx));
        cx.update(|cx| {
            assert!(!page.read(cx).is_expanded(BehaviorCard::Titles));
        });

        page.update(cx, |p, cx| p.toggle(BehaviorCard::Goals, cx));
        cx.update(|cx| {
            assert!(page.read(cx).is_expanded(BehaviorCard::Goals));
        });
    }
}
