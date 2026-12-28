//! Settings → Workflows: segmented in-page tabs hosting Commands and Subagents
//! on the selected host.

use gpui::{
    Context, Entity, EventEmitter, IntoElement, Render, SharedString, Subscription, Window, div,
    prelude::*, px,
};

use super::commands::{CommandsEvent, CommandsPage};
use super::device_target::DeviceTarget;
use super::nav_model::WorkflowsTab;
use super::subagents::SubagentsPage;
use super::widgets;
use crate::kit::theme::{Theme, ink};
use crate::state::AppState;

pub struct WorkflowsPage {
    state: Entity<AppState>,
    target: Entity<DeviceTarget>,
    shown: Vec<String>,
    active_tab: WorkflowsTab,
    commands: Option<Entity<CommandsPage>>,
    commands_sub: Option<Subscription>,
    subagents: Option<Entity<SubagentsPage>>,
}

impl EventEmitter<CommandsEvent> for WorkflowsPage {}

impl WorkflowsPage {
    pub fn new(
        state: Entity<AppState>,
        target: Entity<DeviceTarget>,
        shown: Vec<String>,
        initial_tab: WorkflowsTab,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut page = Self {
            state,
            target,
            shown,
            active_tab: initial_tab,
            commands: None,
            commands_sub: None,
            subagents: None,
        };
        page.ensure_active_tab(cx);
        page
    }

    #[cfg(test)]
    pub fn active_tab(&self) -> WorkflowsTab {
        self.active_tab
    }

    pub fn set_tab(&mut self, tab: WorkflowsTab, cx: &mut Context<Self>) {
        if self.active_tab != tab {
            self.active_tab = tab;
        }
        self.ensure_active_tab(cx);
        cx.notify();
    }

    fn ensure_active_tab(&mut self, cx: &mut Context<Self>) {
        match self.active_tab {
            WorkflowsTab::Commands => {
                if self.commands.is_none() {
                    let state = self.state.clone();
                    let target = self.target.clone();
                    let shown = self.shown.clone();
                    let page = cx.new(|cx| CommandsPage::new_embedded(state, target, shown, cx));
                    self.commands_sub = Some(cx.subscribe(
                        &page,
                        |this: &mut Self, _, event: &CommandsEvent, cx| {
                            let CommandsEvent::Changed(shown) = event;
                            this.shown = shown.clone();
                            cx.emit(CommandsEvent::Changed(shown.clone()));
                        },
                    ));
                    self.commands = Some(page);
                }
            }
            WorkflowsTab::Subagents => {
                if self.subagents.is_none() {
                    let state = self.state.clone();
                    let target = self.target.clone();
                    self.subagents =
                        Some(cx.new(|cx| SubagentsPage::new_embedded(state, target, cx)));
                }
            }
        }
    }

    fn render_tabs(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .mt(px(20.0))
            .p(px(3.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(theme.border)
            .bg(ink(0.03))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .self_start()
            .children(WorkflowsTab::ALL.into_iter().map(|tab| {
                let selected = tab == self.active_tab;
                let id = match tab {
                    WorkflowsTab::Commands => "workflows-tab-commands",
                    WorkflowsTab::Subagents => "workflows-tab-subagents",
                };
                div()
                    .id(id)
                    .debug_selector(move || id.to_string())
                    .role(gpui::Role::Button)
                    .aria_label(tab.label())
                    .tab_index(0)
                    .px(px(14.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .text_size(px(12.5))
                    .font_weight(if selected {
                        gpui::FontWeight::MEDIUM
                    } else {
                        gpui::FontWeight::NORMAL
                    })
                    .bg(if selected {
                        theme.surface_card
                    } else {
                        gpui::transparent_black()
                    })
                    .text_color(if selected {
                        theme.text
                    } else {
                        theme.text_muted
                    })
                    .cursor_pointer()
                    .when(!selected, |el| {
                        el.hover(|s| s.bg(ink(0.04)).text_color(theme.text))
                    })
                    .on_click(cx.listener(move |page, _, _, cx| page.set_tab(tab, cx)))
                    .child(SharedString::from(tab.label()))
            }))
    }
}

impl Render for WorkflowsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_active_tab(cx);
        let theme = Theme::of(cx).clone();
        let tab_body = match self.active_tab {
            WorkflowsTab::Commands => self
                .commands
                .as_ref()
                .map(|page| page.clone().into_any_element()),
            WorkflowsTab::Subagents => self
                .subagents
                .as_ref()
                .map(|page| page.clone().into_any_element()),
        };

        div()
            .id("workflows-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                widgets::page_column()
                    .child(widgets::page_header(&theme, "Workflows", None))
                    .child(
                        widgets::page_subtitle(
                            &theme,
                            "Reusable slash commands and subagent profiles on this host.",
                        )
                        .max_w(px(560.0))
                        .line_height(px(20.0)),
                    )
                    .child(self.render_tabs(&theme, cx))
                    .child(div().mt(px(18.0)).children(tab_body)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn workflows_page_switches_tabs_and_preserves_initial_tab(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let (state, target) = cx.update(|cx| {
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
            crate::widgets::text_input::init(cx);
            let state = cx.new(|_| AppState::new());
            let target = cx.new(|cx| DeviceTarget::new(state.clone(), cx));
            (state, target)
        });
        let page = cx.update(|cx| {
            cx.new(|cx| WorkflowsPage::new(state, target, Vec::new(), WorkflowsTab::Subagents, cx))
        });
        cx.update(|cx| {
            assert_eq!(page.read(cx).active_tab(), WorkflowsTab::Subagents);
            assert!(page.read(cx).subagents.is_some());
        });
        page.update(cx, |p, cx| p.set_tab(WorkflowsTab::Commands, cx));
        cx.update(|cx| {
            assert_eq!(page.read(cx).active_tab(), WorkflowsTab::Commands);
            assert!(page.read(cx).commands.is_some());
        });
    }
}
