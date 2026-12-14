//! Drawing a permission card's sections ([`super::permission_card::CardView`],
//! docs/design/permission-card.md §6.1) on the desktop: the composer's card and
//! the Needs you card draw the same pieces, at their own sizes. Neutral ink
//! throughout: the header is one line, "Permission request · <category>"
//! (docs/development/permission-card-3.md), and a floor case differs only by
//! its header icon, a warning triangle in the same ink as the shield.
//! Code segments use the code face on inline code's neutral wash, labels are
//! muted, and a marked span in the details gets the same wash, its kind in
//! the tooltip. The wash is the transcript's inline-code box
//! ([`crate::markdown::render::CodeWashes`]): rounded, padded past the
//! glyphs, a thin-space margin where it meets unwashed text, one box per
//! wrapped line; the margins copy as nothing.

use std::sync::Arc;

use cypher_proto::CardSegment;
use gpui::{
    AnyElement, AnyView, Context, FontWeight, Hsla, InteractiveText, SharedString, StyledText,
    TextRun, Window, div, prelude::*, px,
};

use super::permission_card::{CardTone, CardView, field_parts, mark_label};
use crate::kit::theme::{MonoStyled, Theme};
use crate::markdown::render::CodeWashes;
use crate::markdown::selection::SelectionScope;

/// The sizes and spacing a surface draws a card at: every gap on the card
/// comes from here (iOS twin: `PermissionCardMetrics`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct CardSizes {
    /// The header line ("Permission request · <category>").
    pub header: f32,
    pub title: f32,
    pub title_line: f32,
    pub body: f32,
    /// The body's line height (about 1.55 of it).
    pub line: f32,
    pub code: f32,
    pub code_line: f32,
    /// Between the field rows (and the rows inside the fold).
    pub field_gap: f32,
    /// Above the title: the room between the header and it.
    pub title_above: f32,
    /// Below the title, above the first field.
    pub title_below: f32,
    /// Above and below the thin rule over the required line.
    pub rule_above: f32,
    pub rule_below: f32,
    /// Above the Details fold.
    pub fold_above: f32,
    /// Above the button row.
    pub actions_above: f32,
}

/// The composer's card.
pub(crate) const COMPOSER_SIZES: CardSizes = CardSizes {
    header: 12.5,
    title: 15.0,
    title_line: 23.0,
    body: 13.0,
    line: 20.0,
    code: 12.0,
    code_line: 18.5,
    field_gap: 9.0,
    title_above: 11.0,
    title_below: 13.0,
    rule_above: 14.0,
    rule_below: 11.0,
    fold_above: 12.0,
    actions_above: 15.0,
};

/// A Needs you card (a size smaller, like its other cards; the same room).
pub(crate) const NEEDS_SIZES: CardSizes = CardSizes {
    header: 11.5,
    title: 13.5,
    title_line: 21.0,
    body: 12.0,
    line: 18.5,
    code: 11.5,
    code_line: 17.5,
    field_gap: 9.0,
    title_above: 11.0,
    title_below: 13.0,
    rule_above: 14.0,
    rule_below: 11.0,
    fold_above: 12.0,
    actions_above: 15.0,
};

/// What the header says before the category where the card has no heading
/// of its own (an earlier Runtime's card, or the plain-text request).
pub(crate) const DEFAULT_HEADING: &str = "Permission request";

/// The header's icon: the tone, in neutral ink — a shield, or a warning
/// triangle where a floor row holds the request.
pub(crate) fn tone_icon(tone: CardTone) -> &'static str {
    match tone {
        CardTone::Neutral => crate::kit::icons::SHIELD_CHECK,
        CardTone::Warning => crate::kit::icons::DANGER_TRIANGLE,
    }
}

/// The header's words as one text: "Permission request" in the muted header
/// ink, a thin middle dot in a lighter ink, the category in the body ink and
/// semibold. `category` is `None` for a request without a card. Never who
/// asks: a subagent's request names it in the card's "Requested by" field
/// only (docs/development/permission-card-3b.md).
pub(crate) fn header_text(heading: &str, category: Option<&str>, theme: &Theme) -> StyledText {
    let heading = heading.to_owned();
    let run = |text: &str, color: Hsla, weight: FontWeight| {
        let mut font = gpui::font(theme.font_sans.clone());
        font.weight = weight;
        TextRun {
            len: text.len(),
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
            font_size: None,
        }
    };
    let mut text = heading.clone();
    let mut runs = vec![run(&heading, theme.text_muted, FontWeight::MEDIUM)];
    if let Some(category) = category.filter(|category| !category.is_empty()) {
        const DOT: &str = " · ";
        text.push_str(DOT);
        text.push_str(category);
        runs.push(run(DOT, theme.text_faint, FontWeight::NORMAL));
        runs.push(run(category, theme.text, FontWeight::SEMIBOLD));
    }
    StyledText::new(text).with_runs(runs)
}

/// The header line for a surface without a header of its own (the Needs you
/// card): the tone's icon, then [`header_text`].
pub(crate) fn header_line(view: &CardView, sizes: CardSizes, theme: &Theme) -> gpui::Div {
    let heading = view.heading.as_deref().unwrap_or(DEFAULT_HEADING);
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(6.0))
        .text_size(px(sizes.header))
        .line_height(px(sizes.line))
        .child(
            crate::kit::icons::icon(tone_icon(view.tone))
                .size(px(sizes.header + 0.5))
                .flex_none()
                .mt(px((sizes.line - sizes.header - 0.5) / 2.0))
                .text_color(theme.text_muted),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(header_text(heading, Some(&view.risk), theme)),
        )
}

/// Text a card part selects and copies under: the surface's scope and the
/// part's key. `None` where the surface's text doesn't select.
pub(crate) type Select<'a> = Option<(SelectionScope, &'a dyn Fn(&str) -> Arc<str>)>;

/// A run of segments laid out as one text.
pub(crate) struct CardText {
    pub text: SharedString,
    pub runs: Vec<TextRun>,
    /// The washed ranges (code segments outside a monospace base, and
    /// marks), adjacent ones merged; painted as rounded boxes, never as a
    /// run's square background.
    pub washes: Vec<std::ops::Range<usize>>,
    /// Each marked span's range and kind (its tooltip).
    pub marks: Vec<(std::ops::Range<usize>, &'static str)>,
    /// The thin-space margins, each copying as nothing; `None` without any.
    pub copy: Option<crate::markdown::render::CopySources>,
}

/// The segments as one text and its runs: plain in `color` at `weight`,
/// labels muted, code in the code face, code and marks washed. A washed
/// span meeting unwashed text gets the transcript's thin-space margin there
/// ([`crate::markdown::render::INLINE_CODE_MARGIN`]), so its rounded box
/// clears the neighbouring glyphs; inside a monospace base only marks wash.
pub(crate) fn runs(
    segments: &[CardSegment],
    color: Hsla,
    weight: FontWeight,
    mono_base: bool,
    theme: &Theme,
) -> CardText {
    use crate::markdown::render::INLINE_CODE_MARGIN;
    let mut text = String::new();
    let mut runs = Vec::with_capacity(segments.len());
    let mut washes: Vec<std::ops::Range<usize>> = Vec::new();
    let mut marks = Vec::new();
    let mut copy = Vec::new();
    let mut sans = gpui::font(theme.font_sans.clone());
    sans.weight = weight;
    let mut previous_washed = None;
    for segment in segments.iter().filter(|segment| !segment.text.is_empty()) {
        let washed = segment.mark.is_some() || (segment.code && !mono_base);
        if previous_washed.is_some_and(|was| was != washed) {
            let at = text.len();
            text.push_str(INLINE_CODE_MARGIN);
            copy.push((at..text.len(), String::new()));
            runs.push(TextRun {
                len: INLINE_CODE_MARGIN.len(),
                font: sans.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
                font_size: None,
            });
        }
        previous_washed = Some(washed);
        let mut font = if mono_base || segment.code {
            theme.mono()
        } else {
            sans.clone()
        };
        font.weight = weight;
        // Inline code's own neutral ink, as in the transcript.
        let color = if segment.label {
            theme.text_muted
        } else if segment.code || segment.mark.is_some() {
            crate::kit::theme::inline_code_text(theme)
        } else {
            color
        };
        let start = text.len();
        text.push_str(&segment.text);
        let range = start..text.len();
        if washed {
            match washes.last_mut() {
                Some(last) if last.end == start => last.end = range.end,
                _ => washes.push(range.clone()),
            }
        }
        if let Some(mark) = segment.mark.as_deref() {
            marks.push((range.clone(), mark_label(mark)));
        }
        runs.push(TextRun {
            len: segment.text.len(),
            font,
            color,
            // The wash is painted as rounded boxes under the text
            // (`CodeWashes`); a run background could only be square.
            background_color: None,
            underline: None,
            strikethrough: None,
            font_size: None,
        });
    }
    CardText {
        text: text.into(),
        runs,
        washes,
        marks,
        copy: (!copy.is_empty()).then(|| copy.into()),
    }
}

/// The rounded washes under a card text: the transcript's, at the code's
/// own size (the card sets code at the text's size).
fn card_washes(washes: Vec<std::ops::Range<usize>>, theme: &Theme) -> CodeWashes {
    CodeWashes {
        ranges: washes,
        color: crate::kit::theme::inline_code_wash(theme),
        mono: theme.mono(),
        scale: 1.0,
    }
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
    let CardText {
        text,
        runs,
        washes,
        marks,
        copy,
    } = runs(segments, color, weight, mono_base, theme);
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
    crate::markdown::render::code_washed_element(
        text,
        layout,
        inner,
        card_washes(washes, theme),
        select.as_ref().map(|(scope, key)| (*scope, key(id))),
        copy,
        theme,
    )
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
        .gap(px(sizes.field_gap))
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

/// The sections above the fold. The formal layout: the header line
/// ("Permission request · <category>", [`header_line`]) where the surface
/// has none of its own, the title where it doesn't title the card itself,
/// the fields, a thin rule and the required line. An earlier card: the
/// header, the title, why it asks, and the relation.
///
/// `with_header`: the card draws its header line; a surface whose own header
/// already is that line (the composer's wizard header) leaves it out.
/// `with_title`: the card draws its title; the Needs you card titles it in
/// its own head, above the header line.
pub(crate) fn card_head(
    view: &CardView,
    with_header: bool,
    with_title: bool,
    sizes: CardSizes,
    select: Select<'_>,
    theme: &Theme,
) -> gpui::Div {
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
        .when(with_header, |el| el.child(header_line(view, sizes, theme)))
        .when(with_title, |el| {
            el.child(
                div()
                    .when(with_header, |el| el.mt(px(sizes.title_above)))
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
            el.child(div().mt(px(sizes.title_below)).child(field_rows(
                "card-field",
                &view.relation,
                sizes,
                &select,
                theme,
            )))
            .child(div().mt(px(sizes.rule_above)).h(px(1.0)).bg(theme.border))
            .child(
                div()
                    .mt(px(sizes.rule_below))
                    .child(paragraph("card-why", &view.why, theme.text)),
            )
        })
        .when(!formal, |el| {
            el.child(
                div()
                    .mt(px(sizes.title_below))
                    .child(paragraph("card-why", &view.why, theme.text)),
            )
        })
        .when(!formal && !view.relation.is_empty(), |el| {
            el.child(
                div()
                    .mt(px(sizes.field_gap))
                    .flex()
                    .flex_col()
                    .gap(px(sizes.field_gap))
                    .children(view.relation.iter().enumerate().map(|(ix, segments)| {
                        paragraph(&format!("card-relation{ix}"), segments, theme.text)
                    })),
            )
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
    let fold = segments_element(
        "card-fold",
        &view.fold,
        theme.text_muted,
        FontWeight::NORMAL,
        false,
        &None,
        theme,
    );
    div()
        .id(id)
        .mt(px(sizes.fold_above))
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
                .child(fold),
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
        .mt(px(sizes.field_gap))
        .flex()
        .flex_col()
        .gap(px(sizes.field_gap))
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
    fn the_tone_is_the_header_icon_and_nothing_else() {
        assert_eq!(
            tone_icon(CardTone::Neutral),
            crate::kit::icons::SHIELD_CHECK
        );
        assert_eq!(
            tone_icon(CardTone::Warning),
            crate::kit::icons::DANGER_TRIANGLE
        );
        // Every gap on the card comes from its sizes; the body's line height
        // is about 1.55 of its size on both surfaces.
        for sizes in [COMPOSER_SIZES, NEEDS_SIZES] {
            let ratio = sizes.line / sizes.body;
            assert!((1.5..=1.6).contains(&ratio), "{ratio}");
            assert!(sizes.field_gap >= 8.0);
        }
    }

    fn code(text: &str) -> CardSegment {
        CardSegment {
            code: true,
            ..seg(text)
        }
    }

    fn marked(text: &str) -> CardSegment {
        CardSegment {
            mark: Some("credential".into()),
            ..seg(text)
        }
    }

    /// What a full selection of the text copies: the margins drop out.
    fn copied(card: &CardText) -> String {
        match &card.copy {
            Some(subs) => {
                crate::markdown::selection::substitute(&card.text, &(0..card.text.len()), subs)
            }
            None => card.text.to_string(),
        }
    }

    #[test]
    fn code_is_a_rounded_padded_box_like_the_transcripts() {
        use crate::markdown::render::INLINE_CODE_MARGIN as M;
        for theme in [Theme::light(), Theme::dark()] {
            // "Read credentials file `.env`", and a Target row "`.env` · in project".
            let title = [seg("Read credentials file "), code(".env")];
            let card = runs(&title, theme.text, FontWeight::SEMIBOLD, false, &theme);
            assert_eq!(card.text.as_ref(), format!("Read credentials file {M}.env"));
            assert_eq!(card.washes, vec![card.text.len() - 4..card.text.len()]);
            assert_eq!(&card.text[card.washes[0].clone()], ".env");
            assert_eq!(copied(&card), "Read credentials file .env");
            // No square run background anywhere: the wash is painted as
            // rounded boxes under the text.
            assert!(card.runs.iter().all(|run| run.background_color.is_none()));
            assert_eq!(
                card.runs.iter().map(|run| run.len).sum::<usize>(),
                card.text.len()
            );
            // The title stays bold, margins included.
            assert!(
                card.runs
                    .iter()
                    .all(|run| run.font.weight == FontWeight::SEMIBOLD)
            );

            let target = [code(".env"), seg(" · in project")];
            let card = runs(&target, theme.text, FontWeight::NORMAL, false, &theme);
            assert_eq!(card.text.as_ref(), format!(".env{M} · in project"));
            assert_eq!(card.washes, vec![0..4]);
            assert_eq!(copied(&card), ".env · in project");
            // A value that starts with code is set in by the box's padding,
            // so its box starts at the value column's edge (no overhang);
            // one that starts with prose is not set in.
            assert_eq!(
                card_washes(card.washes.clone(), &theme).lead_inset(),
                crate::markdown::render::INLINE_CODE_PAD_X
            );
            let prose_first = runs(&title, theme.text, FontWeight::SEMIBOLD, false, &theme);
            assert_eq!(card_washes(prose_first.washes, &theme).lead_inset(), 0.0);

            // Adjacent code and a mark share one box; the mark's tooltip
            // range follows the margins.
            let mixed = [seg("run "), code("cat "), marked(".env"), seg(" now")];
            let card = runs(&mixed, theme.text, FontWeight::NORMAL, false, &theme);
            assert_eq!(card.text.as_ref(), format!("run {M}cat .env{M} now"));
            assert_eq!(card.washes.len(), 1);
            assert_eq!(&card.text[card.washes[0].clone()], "cat .env");
            assert_eq!(card.marks.len(), 1);
            assert_eq!(&card.text[card.marks[0].0.clone()], ".env");
            assert_eq!(copied(&card), "run cat .env now");

            // Plain text: nothing added, nothing washed.
            let card = runs(
                &[seg("plain")],
                theme.text,
                FontWeight::NORMAL,
                false,
                &theme,
            );
            assert_eq!(card.text.as_ref(), "plain");
            assert!(card.washes.is_empty() && card.copy.is_none());
        }
    }

    #[test]
    fn inside_a_monospace_base_only_marks_wash() {
        use crate::markdown::render::INLINE_CODE_MARGIN as M;
        let theme = Theme::light();
        let details = [code("cat "), code("notes.txt")];
        let card = runs(&details, theme.text, FontWeight::NORMAL, true, &theme);
        assert_eq!(card.text.as_ref(), "cat notes.txt");
        assert!(card.washes.is_empty() && card.copy.is_none());

        let details = [seg("cat "), marked(".env")];
        let card = runs(&details, theme.text, FontWeight::NORMAL, true, &theme);
        assert_eq!(card.text.as_ref(), format!("cat {M}.env"));
        assert_eq!(&card.text[card.washes[0].clone()], ".env");
        assert_eq!(copied(&card), "cat .env");
        assert!(card.runs.iter().all(|run| run.background_color.is_none()));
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
