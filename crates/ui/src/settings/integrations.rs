//! Settings → Integrations: segmented in-page tabs hosting MCP servers and
//! GitHub sign-in on the selected host.

use gpui::{Context, Entity, IntoElement, Render, SharedString, Window, div, prelude::*, px};

use super::device_target::DeviceTarget;
use super::github::GithubPage;
use super::mcp::McpPage;
use super::nav_model::IntegrationsTab;
use super::widgets;
use crate::kit::theme::{Theme, ink};
use crate::state::AppState;

pub struct IntegrationsPage {
    state: Entity<AppState>,
    target: Entity<DeviceTarget>,
    active_tab: IntegrationsTab,
    mcp: Option<Entity<McpPage>>,
    github: Option<Entity<GithubPage>>,
}

impl IntegrationsPage {
    pub fn new(
        state: Entity<AppState>,
        target: Entity<DeviceTarget>,
        initial_tab: IntegrationsTab,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut page = Self {
            state,
            target,
            active_tab: initial_tab,
            mcp: None,
            github: None,
        };
        page.ensure_active_tab(cx);
        page
    }

    #[cfg(test)]
    pub fn active_tab(&self) -> IntegrationsTab {
        self.active_tab
    }

    pub fn set_tab(&mut self, tab: IntegrationsTab, cx: &mut Context<Self>) {
        if self.active_tab != tab {
            self.active_tab = tab;
        }
        self.ensure_active_tab(cx);
        cx.notify();
    }

    fn ensure_active_tab(&mut self, cx: &mut Context<Self>) {
        match self.active_tab {
            IntegrationsTab::Mcp => {
                if self.mcp.is_none() {
                    let state = self.state.clone();
                    let target = self.target.clone();
                    self.mcp = Some(cx.new(|cx| McpPage::new_embedded(state, target, cx)));
                }
            }
            IntegrationsTab::Github => {
                if self.github.is_none() {
                    let state = self.state.clone();
                    let target = self.target.clone();
                    self.github = Some(cx.new(|cx| GithubPage::new_embedded(state, target, cx)));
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
            .children(IntegrationsTab::ALL.into_iter().map(|tab| {
                let selected = tab == self.active_tab;
                let id = match tab {
                    IntegrationsTab::Mcp => "integrations-tab-mcp",
                    IntegrationsTab::Github => "integrations-tab-github",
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

impl Render for IntegrationsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_active_tab(cx);
        let theme = Theme::of(cx).clone();
        let tab_body = match self.active_tab {
            IntegrationsTab::Mcp => self
                .mcp
                .as_ref()
                .map(|page| page.clone().into_any_element()),
            IntegrationsTab::Github => self
                .github
                .as_ref()
                .map(|page| page.clone().into_any_element()),
        };

        div()
            .id("integrations-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                widgets::page_column()
                    .child(widgets::page_header(&theme, "Integrations", None))
                    .child(
                        widgets::page_subtitle(
                            &theme,
                            "External tool servers and repository connections on this host.",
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
    fn integrations_page_switches_tabs_and_preserves_initial_tab(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let (state, target) = cx.update(|cx| {
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
            crate::widgets::text_input::init(cx);
            let state = cx.new(|_| AppState::new());
            let target = cx.new(|cx| DeviceTarget::new(state.clone(), cx));
            (state, target)
        });
        let page = cx.update(|cx| {
            cx.new(|cx| IntegrationsPage::new(state, target, IntegrationsTab::Github, cx))
        });
        cx.update(|cx| {
            assert_eq!(page.read(cx).active_tab(), IntegrationsTab::Github);
            assert!(page.read(cx).github.is_some());
        });
        page.update(cx, |p, cx| p.set_tab(IntegrationsTab::Mcp, cx));
        cx.update(|cx| {
            assert_eq!(page.read(cx).active_tab(), IntegrationsTab::Mcp);
            assert!(page.read(cx).mcp.is_some());
        });
    }
}
