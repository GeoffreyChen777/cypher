//! Drawing a permission card's sections ([`super::permission_card::CardView`],
//! docs/design/permission-card.md §6.1) on the desktop: the composer's card and
//! the Needs you card draw the same pieces, at their own sizes. Neutral ink
//! throughout; only a floor case's risk line takes the muted warning tone.
//! Code segments use the code face on inline code's neutral wash, labels are
//! muted, and a marked span in the details gets the same wash, its kind in
//! the tooltip.

use std::sync::Arc;

use cypher_proto::CardSegment;
use gpui::{
    AnyElement, AnyView, Context, FontWeight, Hsla, InteractiveText, SharedString, StyledText,
    TextRun, Window, div, prelude::*, px,
};

use super::permission_card::{CardTone, CardView, RISK_DOT, field_parts, mark_label};
use crate::kit::theme::{MonoStyled, Theme};
use crate::markdown::selection::SelectionScope;

/// The sizes a surface draws a card at.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CardSizes {
    pub risk: f32,
    pub title: f32,
    pub title_line: f32,
    pub body: f32,
    pub line: f32,
    pub code: f32,
    pub code_line: f32,
}

/// The composer's card.
pub(crate) const COMPOSER_SIZES: CardSizes = CardSizes {
    risk: 12.0,
    title: 15.0,
    title_line: 21.0,
    body: 13.0,
    line: 18.0,
    code: 12.0,
    code_line: 17.0,
};

/// A Needs you card (a size smaller, like its other cards).
pub(crate) const NEEDS_SIZES: CardSizes = CardSizes {
    risk: 11.5,
    title: 13.5,
    title_line: 19.0,
    body: 12.0,
    line: 17.0,
    code: 11.5,
    code_line: 16.0,
};

/// Text a card part selects and copies under: the surface's scope and the
/// part's key. `None` where the surface's text doesn't select.
pub(crate) type Select<'a> = Option<(SelectionScope, &'a dyn Fn(&str) -> Arc<str>)>;

/// The risk line's colour: neutral ink, or the floor's muted warning tone.
pub(crate) fn risk_tint(tone: CardTone, theme: &Theme) -> Hsla {
    match tone {
        CardTone::Neutral => theme.text_muted,
        CardTone::Warning => theme.warning_muted,
    }
}

/// The segments as one text and its runs: plain in `color` at `weight`,
/// labels muted, code in the code face, marks washed.
pub(crate) fn runs(
    segments: &[CardSegment],
    color: Hsla,
    weight: FontWeight,
    mono_base: bool,
    theme: &Theme,
) -> (SharedString, Vec<TextRun>) {
    let mut text = String::new();
    let mut runs = Vec::with_capacity(segments.len());
    for segment in segments.iter().filter(|segment| !segment.text.is_empty()) {
        let code = mono_base || segment.code;
        let mut font = if code {
            theme.mono()
        } else {
            gpui::font(theme.font_sans.clone())
        };
        font.weight = weight;
        // Inline code's own neutral ink and wash, as in the transcript.
        let color = if segment.label {
            theme.text_muted
        } else if segment.code || segment.mark.is_some() {
            crate::kit::theme::inline_code_text(theme)
        } else {
            color
        };
        let wash = (segment.mark.is_some() || (segment.code && !mono_base))
            .then(|| crate::kit::theme::inline_code_wash(theme));
        text.push_str(&segment.text);
        runs.push(TextRun {
            len: segment.text.len(),
            font,
            color,
            background_color: wash,
            underline: None,
            strikethrough: None,
            font_size: None,
        });
    }
    (text.into(), runs)
}

/// One run of segments as an element: selectable when the surface's text
/// is, a marked span's kind in its tooltip.
fn segments_element(
    id: &str,
    segments: &[CardSegment],
    color: Hsla,
    weight: FontWeight,
    mono_base: bool,
    select: &Select<'_>,
    theme: &Theme,
) -> AnyElement {
    let (text, runs) = runs(segments, color, weight, mono_base, theme);
    let marks: Vec<(std::ops::Range<usize>, &'static str)> = {
        let mut at = 0;
        segments
            .iter()
            .filter_map(|segment| {
                let range = at..at + segment.text.len();
                at = range.end;
                Some((range, mark_label(segment.mark.as_deref()?)))
            })
            .collect()
    };
    let styled = StyledText::new(text.clone()).with_runs(runs);
    let layout = styled.layout().clone();
    let inner = if marks.is_empty() {
        styled.into_any_element()
    } else {
        InteractiveText::new(SharedString::from(format!("{id}-text")), styled)
            .tooltip(move |ix, _, cx| {
                let (_, label) = marks.iter().find(|(range, _)| range.contains(&ix))?;
                let label = SharedString::from(*label);
                Some(AnyView::from(cx.new(|_| MarkTip(label))))
            })
            .into_any_element()
    };
    match select {
        Some((scope, key)) => {
            crate::markdown::render::selectable_element(*scope, key(id), text, layout, inner, theme)
        }
        None => inner,
    }
}

/// Label/value rows (the formal layout's fields, and the rows inside its
/// fold): the label muted in a column sized by the body text, the value
/// wrapping beside it.
fn field_rows(
    id: &str,
    rows: &[Vec<CardSegment>],
    sizes: CardSizes,
    select: &Select<'_>,
    theme: &Theme,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .children(rows.iter().enumerate().map(|(ix, row)| {
            let (label, value) = field_parts(row);
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(10.0))
                .text_size(px(sizes.body))
                .line_height(px(sizes.line))
                .children(label.map(|label| {
                    div()
                        .flex_none()
                        .w(px(sizes.body * 7.6))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(label))
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .cursor_text()
                        .child(segments_element(
                            &format!("{id}{ix}"),
                            value,
                            theme.text,
                            FontWeight::NORMAL,
                            false,
                            select,
                            theme,
                        )),
                )
        }))
}

/// The sections above the fold. The formal layout: the header
/// ("Permission request · <category>"), the title (where the surface doesn't
/// title the card itself), the fields, a thin rule and the required line. An
/// earlier card: the risk line, the title, why it asks, and the relation.
///
/// `with_heading`: the header line says "Permission request" too; a surface
/// whose own header already says it (the composer's) shows the category alone.
pub(crate) fn card_head(
    view: &CardView,
    with_title: bool,
    with_heading: bool,
    sizes: CardSizes,
    select: Select<'_>,
    theme: &Theme,
) -> gpui::Div {
    let tint = risk_tint(view.tone, theme);
    let risk = div()
        .flex()
        .flex_row()
        .items_center()
        .text_size(px(sizes.risk))
        .line_height(px(sizes.line))
        .text_color(tint)
        .child(SharedString::from(if with_heading {
            format!("{RISK_DOT}{}", view.header())
        } else {
            format!("{RISK_DOT}{}", view.risk)
        }));
    let paragraph = |id: &str, segments: &[CardSegment], color: Hsla| {
        div()
            .min_w_0()
            .text_size(px(sizes.body))
            .line_height(px(sizes.line))
            .cursor_text()
            .child(segments_element(
                id,
                segments,
                color,
                FontWeight::NORMAL,
                false,
                &select,
                theme,
            ))
    };
    let formal = view.formal();
    div()
        .flex()
        .flex_col()
        .child(risk)
        .when(with_title, |el| {
            el.child(
                div()
                    .mt(px(2.0))
                    .min_w_0()
                    .text_size(px(sizes.title))
                    .line_height(px(sizes.title_line))
                    .cursor_text()
                    .child(segments_element(
                        "card-title",
                        &view.title,
                        theme.text,
                        FontWeight::SEMIBOLD,
                        false,
                        &select,
                        theme,
                    )),
            )
        })
        .when(formal, |el| {
            el.child(div().mt(px(8.0)).child(field_rows(
                "card-field",
                &view.relation,
                sizes,
                &select,
                theme,
            )))
            .child(div().mt(px(8.0)).h(px(1.0)).bg(theme.border))
            .child(
                div()
                    .mt(px(8.0))
                    .child(paragraph("card-why", &view.why, theme.text)),
            )
        })
        .when(!formal, |el| {
            el.child(
                div()
                    .mt(px(6.0))
                    .child(paragraph("card-why", &view.why, theme.text)),
            )
        })
        .when(!formal && !view.relation.is_empty(), |el| {
            el.child(div().mt(px(6.0)).flex().flex_col().gap(px(3.0)).children(
                view.relation.iter().enumerate().map(|(ix, segments)| {
                    paragraph(&format!("card-relation{ix}"), segments, theme.text)
                }),
            ))
        })
}

/// The fold's row: a chevron and its title (what the kept option allows).
/// The caller makes it clickable.
pub(crate) fn fold_row(
    id: impl Into<gpui::ElementId>,
    view: &CardView,
    open: bool,
    sizes: CardSizes,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let (text, runs) = runs(
        &view.fold,
        theme.text_muted,
        FontWeight::NORMAL,
        false,
        theme,
    );
    div()
        .id(id)
        .mt(px(8.0))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(6.0))
        .cursor_pointer()
        .child(
            crate::kit::icons::icon(if open {
                crate::kit::icons::ALT_ARROW_DOWN
            } else {
                crate::kit::icons::ALT_ARROW_RIGHT
            })
            .size(px(11.0))
            .flex_none()
            .mt(px((sizes.line - 11.0) / 2.0))
            .text_color(theme.text_faint),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(sizes.body - 0.5))
                .line_height(px(sizes.line))
                .child(StyledText::new(text).with_runs(runs)),
        )
}

/// The fold's contents: the command, paths or input with its marks, then a
/// write's change. `max_lines` caps each block where the surface is short
/// of room (the rest is in the session).
pub(crate) fn fold_body(
    view: &CardView,
    sizes: CardSizes,
    max_lines: Option<usize>,
    select: Select<'_>,
    theme: &Theme,
) -> gpui::Div {
    let block = |id: &str, child: AnyElement| {
        div()
            .id(SharedString::from(format!("permission-{id}")))
            .max_h(px(180.0))
            .overflow_y_scroll()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(12.0))
            .bg(crate::kit::theme::ink(0.035))
            .text_size(px(sizes.code))
            .line_height(px(sizes.code_line))
            .text_color(theme.text)
            .mono(theme)
            .cursor_text()
            .child(child)
    };
    let more = |lines: usize| {
        div()
            .mt(px(4.0))
            .text_size(px(sizes.body - 1.0))
            .text_color(theme.text_faint)
            .child(SharedString::from(format!(
                "{lines} more line{} in the session",
                if lines == 1 { "" } else { "s" }
            )))
    };
    let (details, details_more) = capped_segments(&view.details, max_lines);
    let change = view.change.as_ref().map(|change| {
        let lines: Vec<&str> = change.lines().collect();
        let keep = max_lines.unwrap_or(usize::MAX).min(lines.len());
        (lines[..keep].join("\n"), lines.len() - keep)
    });
    let caption = |text: String| {
        div()
            .px(px(2.0))
            .text_size(px(sizes.body - 1.0))
            .text_color(theme.text_faint)
            .child(SharedString::from(text))
    };
    div()
        .mt(px(6.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .children(view.body_label.clone().map(caption))
        .child(block(
            "details",
            segments_element(
                "card-details",
                &details,
                theme.text,
                FontWeight::NORMAL,
                true,
                &select,
                theme,
            ),
        ))
        .when(details_more > 0, |el| el.child(more(details_more)))
        .children(change.map(|(text, hidden)| {
            let text = SharedString::from(text);
            let child = match &select {
                Some((scope, key)) => crate::markdown::render::selectable_plain_text(
                    *scope,
                    key("card-change"),
                    text,
                    theme,
                ),
                None => text.into_any_element(),
            };
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .mb(px(4.0))
                        .px(px(2.0))
                        .text_size(px(sizes.body - 1.0))
                        .text_color(theme.text_faint)
                        .child("Change"),
                )
                .child(
                    block("change", child)
                        .bg(theme.code_wash)
                        .text_color(theme.code_text),
                )
                .when(hidden > 0, |el| el.child(more(hidden)))
        }))
        .when(!view.more.is_empty(), |el| {
            el.child(div().mt(px(2.0)).child(field_rows(
                "card-more",
                &view.more,
                sizes,
                &select,
                theme,
            )))
        })
}

/// The segments up to `max_lines` lines, and how many lines were left out.
pub(crate) fn capped_segments(
    segments: &[CardSegment],
    max_lines: Option<usize>,
) -> (Vec<CardSegment>, usize) {
    let Some(max) = max_lines else {
        return (segments.to_vec(), 0);
    };
    let total = segments
        .iter()
        .map(|segment| segment.text.matches('\n').count())
        .sum::<usize>()
        + 1;
    if total <= max {
        return (segments.to_vec(), 0);
    }
    let mut kept = Vec::new();
    let mut breaks = 0;
    for segment in segments {
        let mut text = String::new();
        for ch in segment.text.chars() {
            if ch == '\n' {
                breaks += 1;
                if breaks >= max {
                    break;
                }
            }
            text.push(ch);
        }
        let done = breaks >= max;
        kept.push(CardSegment {
            text,
            ..segment.clone()
        });
        if done {
            break;
        }
    }
    (kept, total - max)
}

/// A marked span's tooltip: what kind of target it is.
struct MarkTip(SharedString);

impl Render for MarkTip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        div()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(theme.border_strong)
            .bg(theme.surface_raised)
            .text_size(px(11.0))
            .text_color(theme.text_muted)
            .child(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(text: &str) -> CardSegment {
        CardSegment {
            text: text.into(),
            code: false,
            label: false,
            mark: None,
        }
    }

    #[test]
    fn a_long_body_keeps_its_first_lines() {
        let body = vec![seg("a\nb\n"), seg("c\nd\ne")];
        let (kept, more) = capped_segments(&body, Some(2));
        assert_eq!(super::super::permission_card::plain(&kept), "a\nb");
        assert_eq!(more, 3);
        let (kept, more) = capped_segments(&body, Some(9));
        assert_eq!(kept, body);
        assert_eq!(more, 0);
    }
}
