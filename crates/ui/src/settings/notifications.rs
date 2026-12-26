//! Settings → Notifications: Desktop chime, banner, routine, and Dock badge
//! preferences. Chimes and desktop banners share one unified transition
//! detector (`shell::notifications`), and the Dock badge counts sessions still
//! waiting on you; this page flips their `UiSettings` flags.
//!
//! The ShortcutsPage arrangement: the page holds a working copy, every flip
//! emits [`NotificationsEvent::Changed`], and the shell persists it. Nothing
//! here talks RPC — every flag is a device-local UI setting.

use gpui::{Context, EventEmitter, SharedString, Window, div, prelude::*, px};

use crate::kit::icons;
use crate::kit::theme::Theme;
use crate::settings::widgets;

#[derive(Debug, Clone)]
pub enum NotificationsEvent {
    /// A toggle flipped — persist all five flags.
    Changed {
        sound: bool,
        desktop: bool,
        background_only: bool,
        standing_routines: bool,
        dock_badge: bool,
    },
}

pub struct NotificationsPage {
    sound: bool,
    desktop: bool,
    background_only: bool,
    standing_routines: bool,
    dock_badge: bool,
}

impl EventEmitter<NotificationsEvent> for NotificationsPage {}

impl NotificationsPage {
    pub fn new(
        sound: bool,
        desktop: bool,
        background_only: bool,
        standing_routines: bool,
        dock_badge: bool,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            sound,
            desktop,
            background_only,
            standing_routines,
            dock_badge,
        }
    }

    fn emit(&self, cx: &mut Context<Self>) {
        cx.emit(NotificationsEvent::Changed {
            sound: self.sound,
            desktop: self.desktop,
            background_only: self.background_only,
            standing_routines: self.standing_routines,
            dock_badge: self.dock_badge,
        });
    }
}

impl Render for NotificationsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let sound = self.sound;
        let desktop = self.desktop;
        let background_only = self.background_only;
        let standing_routines = self.standing_routines;
        let dock_badge = self.dock_badge;
        let card = widgets::section_card(&theme)
            .child(
                widgets::card_row(&theme, true)
                    .child(widgets::row_tile(&theme, icons::VOLUME_LOUD))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(widgets::row_title(&theme, "Sounds"))
                            .child(widgets::meta_line(
                                &theme,
                                vec![
                                    div()
                                        .child(SharedString::from(
                                            "Play a chime for completions, failures, approvals, \
                                             questions, plans, and reminders.",
                                        ))
                                        .into_any_element(),
                                ],
                            )),
                    )
                    .child(
                        widgets::toggle_switch(&theme, sound)
                            .id("notifications-sound-toggle")
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.sound = !this.sound;
                                this.emit(cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                widgets::card_row(&theme, false)
                    .child(widgets::row_tile(&theme, icons::BELL))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(widgets::row_title(&theme, "Desktop notifications"))
                            .child(widgets::meta_line(
                                &theme,
                                vec![
                                    div()
                                        .child(SharedString::from(
                                            "Show a system banner for completions, failures, \
                                             approvals, questions, plans, and reminders.",
                                        ))
                                        .into_any_element(),
                                ],
                            )),
                    )
                    .child(
                        widgets::toggle_switch(&theme, desktop)
                            .id("notifications-desktop-toggle")
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.desktop = !this.desktop;
                                this.emit(cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                // Sub-option of the banner row: dimmed + inert while banners
                // are off (the harnesses not-installed treatment).
                widgets::card_row(&theme, false)
                    .when(!desktop, |el| el.opacity(0.55))
                    .child(widgets::row_tile(&theme, icons::MONITOR))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(widgets::row_title(&theme, "Only when in the background"))
                            .child(widgets::meta_line(
                                &theme,
                                vec![
                                    div()
                                        .child(SharedString::from(
                                            "Skip the banner while a Cypher window is focused — \
                                             the chime already covers it.",
                                        ))
                                        .into_any_element(),
                                ],
                            )),
                    )
                    .child(
                        widgets::toggle_switch(&theme, background_only)
                            .id("notifications-background-toggle")
                            .when(desktop, |el| {
                                el.cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.background_only = !this.background_only;
                                        this.emit(cx);
                                        cx.notify();
                                    }))
                            }),
                    ),
            )
            .child(
                widgets::card_row(&theme, false)
                    .child(widgets::row_tile(&theme, icons::CLOCK))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(widgets::row_title(&theme, "Standing routine notifications"))
                            .child(widgets::meta_line(
                                &theme,
                                vec![
                                    div()
                                        .child(SharedString::from(
                                            "Notify when standing workspace routines finish. \
                                             One-time reminders and routine failures always \
                                             notify.",
                                        ))
                                        .into_any_element(),
                                ],
                            )),
                    )
                    .child(
                        widgets::toggle_switch(&theme, standing_routines)
                            .id("notifications-standing-routines-toggle")
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.standing_routines = !this.standing_routines;
                                this.emit(cx);
                                cx.notify();
                            })),
                    ),
            )
            // Only macOS draws the badge (`notify::set_badge`); elsewhere the
            // row would be a switch with no effect.
            .when(cfg!(target_os = "macos"), |card| {
                card.child(
                    widgets::card_row(&theme, false)
                        .child(widgets::row_tile(&theme, icons::WIDGET))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(widgets::row_title(&theme, "Dock badge"))
                                .child(widgets::meta_line(
                                    &theme,
                                    vec![
                                        div()
                                            .child(SharedString::from(
                                                "Count sessions waiting on you on the Dock \
                                                 icon — finished, failed or asking. Opening \
                                                 a session clears it.",
                                            ))
                                            .into_any_element(),
                                    ],
                                )),
                        )
                        .child(
                            widgets::toggle_switch(&theme, dock_badge)
                                .id("notifications-dock-badge-toggle")
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.dock_badge = !this.dock_badge;
                                    this.emit(cx);
                                    cx.notify();
                                })),
                        ),
                )
            });

        div()
            .id("notifications-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                widgets::page_column()
                    .child(widgets::page_header(&theme, "Notifications", None))
                    .child(
                        widgets::page_subtitle(
                            &theme,
                            "How chimes and banners reach you for completions, failures, \
                             approvals, questions, plans, and reminders.",
                        )
                        .max_w(px(512.0))
                        .line_height(px(20.0)),
                    )
                    .child(card),
            )
    }
}
