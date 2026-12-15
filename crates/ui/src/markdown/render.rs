//! BlockTree → gpui elements.
//!
//! Numbers drive layout (font sizes, line heights, paddings — all constants
//! here); colors are paint. Code blocks render per-line so their height is
//! exactly `lines × line_height`, and syntax highlighting arrives later as
//! recolored `TextRun`s on the identical mono font — layout never changes
//! (mugen's "highlight is pure paint"). Streaming fade-in is a per-appended-
//! chunk opacity veil over the text runs (see [`super::veil`]) — opacity only,
//! zero translate, applied after layout-relevant properties are fixed.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use cypher_syntax::{HighlightKind, HighlightSpan, HighlightedDocument};
use gpui::{
    AnyElement, BorderStyle, Bounds, FontStyle, FontWeight, Hsla, InteractiveText, SharedString,
    StyledText, TextRun, UnderlineStyle, Window, canvas, div, font, point, prelude::*, px, quad,
    size,
};

use crate::kit::theme::{
    CODE_SCALE, MonoStyled, Theme, code_block_background, inline_code_text, inline_code_wash,
};

use super::code_ref::{self, CodeRef};
use super::math::{self, GlueWidths, MathMetrics};
use super::parser::{Block, BlockTree, InlineRun, InlineStyle, MathKind, TableAlign};
use super::veil::{RowVeil, apply_veil};

/// Gap between markdown blocks inside one message (zeron mdBlockGap).
pub const MD_BLOCK_GAP: f32 = 12.0;
/// Body text size / line height (zeron: 14px / 22px).
pub const MD_TEXT_SIZE: f32 = 14.0;
pub const MD_LINE_HEIGHT: f32 = 22.0;
/// Code block padding.
pub const CODE_PADDING_X: f32 = 12.0;
pub const CODE_PADDING_Y: f32 = 10.0;
/// Corner radius of fenced blocks and artifact cards.
pub const FENCE_RADIUS: f32 = 12.0;

// Table metrics — a port of mugen-markdown 0.6.2's `TableBlock` under zeron's
// resolved md theme. The design is frameless ("flat hairline"): 1px horizontal
// rules under the header and between rows are the only chrome — no outer box,
// no header fill, no corner radius (theme: headerBackground transparent,
// radius 0). Cells use the body scale (14/22) with a uniform 12px padding;
// the header row is weight-700 per `table.headerWeight`.
/// Uniform cell padding in px (zeron `table.cellPadding`).
pub const TABLE_CELL_PADDING: f32 = 12.0;
/// Hairline between rows in px (zeron `table.gap`).
pub const TABLE_DIVIDER: f32 = 1.0;
/// Header row font weight (zeron `table.headerWeight` = 700).
pub const TABLE_HEADER_WEIGHT: FontWeight = FontWeight::BOLD;
/// Floor for a column's max-content share, so a short column ("1k") beside a
/// prose column keeps a readable width (mugen `MIN_COLUMN_CONTENT`).
pub const TABLE_MIN_COLUMN_CONTENT: f32 = 48.0;
/// Minimum rendered column width in px, padding included (zeron
/// `table.minColumnWidth`). Naturally narrower columns keep their content
/// width; wider ones wrap down to this floor, then the table scrolls.
pub const TABLE_MIN_COLUMN_WIDTH: f32 = 96.0;
/// Options for one rendered tree (a transcript row or a whole live message).
pub struct RenderOptions {
    /// Stable row key — prefixes element ids (scroll state, animations).
    pub row_key: SharedString,
    /// Streaming veil state for a live row: newly appended text fades in via
    /// paint-only run opacity, keyed per (element, chunk offset) so each chunk
    /// fades exactly once. `None` renders without fades (completed rows).
    pub veil: Option<Rc<RefCell<RowVeil>>>,
    /// Flatten/shape input cache (see [`RenderCache`]): settled blocks reuse
    /// their flat text + runs across frames instead of rebuilding them — the
    /// per-frame cost of a fading live row stays O(tail block), flat in the
    /// total reply length. `None` rebuilds every pass.
    pub cache: Option<Rc<RefCell<RenderCache>>>,
    /// Frame timestamp driving veil opacities (one clock per render pass).
    pub now: Instant,
    /// Code-block copy-button plumbing: `None` renders no button
    /// (previews outside the transcript).
    pub copy: Option<CopyUi>,
    /// Text-selection lifecycle callbacks: the surface wires
    /// these to show/clear the Comment pill. `None` renders inert (previews).
    pub selection: Option<SelectionUi>,
    /// Which surface scope this tree belongs to — scopes the selection
    /// registry/wash so the transcript and each diff pane select
    /// independently (paint order cannot conflict). Only read when
    /// [`Self::selection`] is `Some`.
    pub scope: super::selection::SelectionScope,
    /// Offered every clicked link first; one it doesn't take (`false`), or
    /// every link when `None`, opens through the system.
    pub link: Option<LinkHandler>,
    /// Called after a diagram fence switched between its diagram and its
    /// source — the block changed height. `None` renders no switch.
    pub diagram_toggled: Option<WindowHandler>,
    /// File references in inline code show as chips that report hover and
    /// clicks here ([`super::code_ref`]). `None` keeps them plain inline
    /// code — surfaces with nothing to preview them against.
    pub code_refs: Option<CodeRefUi>,
    /// Pull request, issue and commit references become links that report
    /// hover and clicks here ([`super::git_ref`]); `None` (a chat without a
    /// git checkout, previews) detects none.
    pub git_refs: Option<super::git_ref::GitRefUi>,
    /// Opens artifact cards and HTML fences' Preview; `None` renders the
    /// cards inert and the fences without the button.
    pub artifact: Option<super::artifact::ArtifactHandler>,
    /// How the tree's patch fences went, for their cards; `None` renders
    /// them inert (surfaces that index no pages).
    pub artifact_patches: Option<super::artifact::PatchLookup>,
    /// Loads and opens image blocks ([`super::image`]); `None` shows only
    /// their captions.
    pub images: Option<super::image::ImageUi>,
    /// Loads and opens file preview blocks ([`super::file_card`]); `None`
    /// shows them as plain file chips.
    pub file_previews: Option<super::file_card::FilePreviewUi>,
    /// The row is still streaming: an artifact whose fence hasn't closed
    /// is still being written.
    pub live: bool,
    /// Paragraph rows fill the width, their slack shared between words
    /// ([`super::justified`]). Only where nothing needs the ordinary text
    /// layout: no selection, veil, formulas or file chips.
    pub justify: bool,
    /// One quiet, neutral tone for the whole tree, for markdown that sits
    /// inside other chrome (a topic card): every run in the theme's
    /// secondary ink, headings included; list numbers, bullets and the
    /// quote rail in faint neutral ink; links, inline code and fences with
    /// no chat colour override and no syntax or diff colour. Layout is the
    /// same as without it. Applied by [`render_tree`]; a surface keeps one
    /// value per row key (the flatten cache doesn't key on it).
    pub muted: bool,
}

/// A link click's destination, offered to the surface: `true` when handled.
pub type LinkHandler = Rc<dyn Fn(&str, &mut Window, &mut gpui::App) -> bool>;

/// A file-reference chip under the pointer.
#[derive(Clone, Debug, PartialEq)]
pub struct CodeRefHover {
    /// The chip's identity: its text element's key and its index there.
    pub key: SharedString,
    /// The row the chip sits in ([`RenderOptions::row_key`]).
    pub row_key: SharedString,
    pub code_ref: CodeRef,
    /// The chip's first visual line, in window coordinates.
    pub anchor: Bounds<gpui::Pixels>,
}

/// The pointer entered a chip (`Some`) or left the one it was on (`None`).
pub type CodeRefHoverHandler = Rc<dyn Fn(Option<CodeRefHover>, &mut Window, &mut gpui::App)>;
/// A chip was clicked.
pub type CodeRefClickHandler = Rc<dyn Fn(CodeRefHover, &mut Window, &mut gpui::App)>;

/// What a surface does with file-reference chips.
#[derive(Clone)]
pub struct CodeRefUi {
    pub on_hover: CodeRefHoverHandler,
    pub on_click: CodeRefClickHandler,
}

/// Selection lifecycle callbacks fired from the frame-scoped selection mouse
/// listeners ([`register_selection_listeners`]) so the owning surface can
/// show and clear the Comment pill. Cloneable `Rc` closures — one instance
/// rides every `RenderOptions` of a transcript.
/// A window-scoped callback with no payload of its own.
pub type WindowHandler = Rc<dyn Fn(&mut Window, &mut gpui::App)>;
/// A settled selection plus the mouse-up position that anchors its pill.
pub type SelectionSettledHandler = Rc<
    dyn Fn(
        super::selection::SelectionSnapshot,
        gpui::Point<gpui::Pixels>,
        &mut Window,
        &mut gpui::App,
    ),
>;
/// One row's code-block copy handler: block index and the code to write.
pub type CopyHandler = Rc<dyn Fn(usize, SharedString, &mut Window, &mut gpui::App)>;

#[derive(Clone)]
pub struct SelectionUi {
    /// A new drag / double / triple-click selection began (mouse-down).
    pub on_started: WindowHandler,
    /// The settled selection was cleared by a mouse-down outside it.
    pub on_cleared: WindowHandler,
    /// A non-empty selection settled on mouse-up, with the mouse-up position
    /// in WINDOW coordinates (the pill's anchor).
    pub on_settled: SelectionSettledHandler,
}

/// Copy-button wiring for one row's code blocks: the handler writes the code
/// to the clipboard and flips a transient per-row "Copied" state owned by the
/// transcript entity; `copied_ix` is the block currently showing feedback.
#[derive(Clone)]
pub struct CopyUi {
    pub handler: CopyHandler,
    pub copied_ix: Option<usize>,
}

impl RenderOptions {
    /// Options for a completed (non-streaming) row — no veil, no cache.
    pub fn settled(row_key: SharedString) -> Self {
        Self {
            row_key,
            veil: None,
            cache: None,
            now: Instant::now(),
            copy: None,
            selection: None,
            scope: super::selection::SelectionScope::Transcript(0),
            link: None,
            diagram_toggled: None,
            code_refs: None,
            git_refs: None,
            artifact: None,
            artifact_patches: None,
            images: None,
            file_previews: None,
            live: false,
            justify: false,
            muted: false,
        }
    }
}

/// The theme a [`RenderOptions::muted`] tree is drawn with: the body ink is
/// the secondary ink, and every chat colour override a run or a fence would
/// otherwise take (links, inline code, fenced code) is dropped, so each of
/// them falls back to that ink and the neutral washes. Markers and the quote
/// rail are decided in [`render_block`] (they name the accent directly).
pub fn muted_theme(theme: &Theme) -> Theme {
    let mut muted = theme.clone();
    muted.text = theme.text_muted;
    muted.markdown_link = None;
    muted.inline_code_text = None;
    muted.inline_code_background = None;
    muted.code_block_background = None;
    muted.code_block_text = Some(theme.text_muted);
    muted
}

/// Cross-frame cache of flatten results, keyed by
/// `(row key, top-level block ix, element discriminator)`.
///
/// During a streaming fade the live row re-renders every frame; without the
/// cache each frame re-derives every block's flat `String` + `TextRun`s —
/// O(reply length) per frame, growing through long replies. The incremental
/// parser only ever touches a suffix of the top-level blocks
/// ([`super::parser::IncrementalParser::stable_prefix_blocks`]), so everything
/// below that boundary is byte-identical and its flatten result (and, via
/// gpui's line-layout cache keyed on identical text+runs, its shaping) can be
/// reused as-is. `SharedString`/`Rc` make the reuse O(1) per block.
/// Cached runs carry a resolved [`gpui::Hsla`] per span, so an entry is only
/// valid for the palette that produced it — content-only keys silently serve
/// dark-mode text onto a light background after an appearance switch.
/// [`RenderCache::sync_palette`] drops everything when the palette moves.
#[derive(Default)]
pub struct RenderCache {
    flats: HashMap<(SharedString, usize, usize), Rc<FlatText>>,
    code: HashMap<(SharedString, usize, usize), Rc<CachedCode>>,
    /// The [`crate::kit::theme::theme_generation`] these entries were shaped under.
    generation: u32,
    style_revision: u64,
    /// Whether the entries were flattened with git references linked, and
    /// under which [`super::git_ref::Unresolved::revision`].
    git_refs: Option<u64>,
}

/// Cached code text/runs (validity: code length + highlight identity).
pub struct CachedCode {
    code_len: usize,
    /// Slice-pointer identity + len of the highlight Arc that produced this.
    hl_key: (usize, usize),
    flat: FlatText,
}

impl RenderCache {
    /// Drop every cached entry for `row`.
    pub fn invalidate_row(&mut self, row: &str) {
        self.flats.retain(|(r, _, _), _| r.as_ref() != row);
        self.code.retain(|(r, _, _), _| r.as_ref() != row);
    }

    pub fn clear(&mut self) {
        self.flats.clear();
        self.code.clear();
    }

    /// Drop every entry if the palette changed since they were shaped. Cheap
    /// enough (one relaxed atomic load) to call on every cache access.
    fn sync_palette(&mut self, theme: &Theme) {
        let generation = crate::kit::theme::theme_generation();
        if self.generation != generation || self.style_revision != theme.text_style_revision {
            self.clear();
            self.generation = generation;
            self.style_revision = theme.text_style_revision;
        }
    }
}

/// Per-line highlight tokens for a code block, or `None` while pending.
pub type CodeHighlight<'a> = Option<&'a [Vec<HighlightSpan>]>;

/// What every block renderer shares: the enclosing top-level block index
/// (cache invalidation scope), the per-element discriminator, and the row's
/// options and theme.
#[derive(Clone, Copy)]
pub struct BlockCtx<'a> {
    pub top_ix: usize,
    pub ix: usize,
    pub opts: &'a RenderOptions,
    pub theme: &'a Theme,
}

impl<'a> BlockCtx<'a> {
    /// A top-level block: its own index is both scope and discriminator.
    pub fn top(ix: usize, opts: &'a RenderOptions, theme: &'a Theme) -> Self {
        Self {
            top_ix: ix,
            ix,
            opts,
            theme,
        }
    }

    /// The same scope, a nested element's discriminator.
    fn nested(self, ix: usize) -> Self {
        Self { ix, ..self }
    }
}

/// Render a whole tree stacked with the md block gap. `highlight` resolves
/// tokens for a top-level block index (code blocks only).
pub fn render_tree(
    tree: &BlockTree,
    opts: &RenderOptions,
    theme: &Theme,
    window: &Window,
    highlight: &dyn Fn(usize) -> Option<std::sync::Arc<HighlightedDocument>>,
) -> AnyElement {
    let muted;
    let theme = if opts.muted {
        muted = muted_theme(theme);
        &muted
    } else {
        theme
    };
    div()
        .flex()
        .flex_col()
        .gap(px(theme.markdown.block_gap))
        .children(tree.blocks.iter().enumerate().map(|(ix, top)| {
            // Muted: code reads in one ink, no syntax colours.
            let document = (!opts.muted).then(|| highlight(ix)).flatten();
            render_block(
                &top.block,
                BlockCtx::top(ix, opts, theme),
                window,
                document
                    .as_deref()
                    .map(|document| document.lines.as_slice()),
            )
        }))
        .into_any_element()
}

/// Render one block (top-level or nested) at `ctx`.
pub fn render_block(
    block: &Block,
    ctx: BlockCtx,
    window: &Window,
    highlight: CodeHighlight,
) -> AnyElement {
    let (ix, theme) = (ctx.ix, ctx.theme);
    match block {
        Block::Paragraph { runs } => match paragraph_segments(runs) {
            None => text_element(
                runs,
                theme.markdown.body_size,
                theme.markdown.body_line_height,
                false,
                ctx,
                window,
            ),
            // Display formulas get rows of their own between the prose.
            Some(segments) => div()
                .flex()
                .flex_col()
                .gap(px(theme.markdown.block_gap))
                .children(segments.iter().enumerate().map(|(si, segment)| {
                    let ctx = ctx.nested(ix * 100 + si);
                    match segment {
                        Segment::Prose(runs) => text_element(
                            runs,
                            theme.markdown.body_size,
                            theme.markdown.body_line_height,
                            false,
                            ctx,
                            window,
                        ),
                        Segment::Display(tex) => render_display_math(tex, ctx, window),
                    }
                }))
                .into_any_element(),
        },
        Block::Heading { level, runs } => {
            let (size, line) = heading_metrics(*level);
            let size = size * theme.markdown.body_size / MD_TEXT_SIZE;
            let line = line * theme.markdown.body_line_height / MD_LINE_HEIGHT;
            text_element(runs, size, line, true, ctx, window)
        }
        // Muted: a diagram or a diff fence is its source, in one ink.
        Block::CodeBlock { language, code, .. } if ctx.opts.muted => {
            render_code_block(language.as_deref(), code, ctx, None)
        }
        Block::CodeBlock {
            language,
            code,
            closed: true,
        } if super::mermaid::is_mermaid_fence(language.as_deref()) => {
            super::mermaid::render(code, ctx, window)
        }
        Block::CodeBlock { language, code, .. }
            if super::diff_fence::is_diff_fence(language.as_deref()) =>
        {
            super::diff_fence::render(code, ctx, highlight)
        }
        Block::CodeBlock { language, code, .. } => {
            render_code_block(language.as_deref(), code, ctx, highlight)
        }
        Block::Artifact {
            kind,
            title,
            code,
            closed,
            patch,
        } => super::artifact::render_card(*kind, title.as_deref(), code, *closed, *patch, ctx),
        Block::BlockQuote { children } => {
            // Muted: a neutral rail and no wash behind it.
            let (rail, wash) = if ctx.opts.muted {
                (theme.border, gpui::transparent_black())
            } else {
                (theme.accent.opacity(0.6), theme.accent.opacity(0.05))
            };
            div()
                // Accent-tinted quote: indigo rail + a whisper of the same hue
                // behind it (the inline-code treatment, dialed down).
                .border_l_2()
                .border_color(rail)
                .bg(wash)
                .rounded_tr(px(6.0))
                .rounded_br(px(6.0))
                .pl(px(12.0))
                .pr(px(10.0))
                .py(px(6.0))
                .flex()
                .flex_col()
                .gap(px(theme.markdown.block_gap * (8.0 / MD_BLOCK_GAP)))
                .text_color(theme.text_muted)
                .children(children.iter().enumerate().map(|(ci, child)| {
                    render_block(child, ctx.nested(ix * 100 + ci), window, None)
                }))
                .into_any_element()
        }
        Block::List {
            ordered_start,
            items,
        } => div()
            .flex()
            .flex_col()
            .gap(px(theme.markdown.block_gap * (4.0 / MD_BLOCK_GAP)))
            .children(items.iter().enumerate().map(|(item_ix, item)| {
                // Accent markers (the inline-code hue): ordered numbers as
                // tinted text, unordered as a REAL 5px disc — the glyph "•"
                // reads too small at 14px. Muted: neutral faint ink.
                let marker_color = list_marker_color(theme, ctx.opts.muted);
                let marker: gpui::AnyElement = match ordered_start {
                    Some(start) => div()
                        .flex_none()
                        .min_w(px(18.0))
                        .text_size(px(theme.markdown.body_size))
                        .line_height(px(theme.markdown.body_line_height))
                        .text_color(marker_color)
                        .child(SharedString::from(format!("{}.", start + item_ix as u64)))
                        .into_any_element(),
                    None => div()
                        .flex_none()
                        .min_w(px(18.0))
                        // Center the disc on the first text line's cap band.
                        .h(px(theme.markdown.body_line_height))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .ml(px(1.0))
                                .w(px(5.0))
                                .h(px(5.0))
                                .rounded_full()
                                .bg(marker_color),
                        )
                        .into_any_element(),
                };
                div().flex().flex_row().gap(px(8.0)).child(marker).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(theme.markdown.block_gap * (4.0 / MD_BLOCK_GAP)))
                        .children(item.iter().enumerate().map(|(ci, child)| {
                            render_block(
                                child,
                                ctx.nested(ix * 100 + item_ix * 10 + ci),
                                window,
                                None,
                            )
                        })),
                )
            }))
            .into_any_element(),
        Block::Table {
            header,
            rows,
            align,
        } => render_table(header, rows, align, ctx, window),
        Block::Image { src, alt, caption } => super::image::render(src, alt, *caption, ctx),
        Block::FilePreview { src, kind } => super::file_card::render(src, *kind, ctx),
        Block::Rule => div()
            .h(px(1.0))
            .w_full()
            .bg(theme.border)
            .into_any_element(),
    }
}

/// A list's numbers and bullets: the accent, or neutral faint ink in a
/// [`RenderOptions::muted`] tree.
pub(crate) fn list_marker_color(theme: &Theme, muted: bool) -> Hsla {
    if muted {
        theme.text_faint
    } else {
        theme.accent.opacity(0.85)
    }
}

/// One piece of a paragraph cut at its display formulas.
enum Segment<'a> {
    Prose(Vec<InlineRun>),
    Display(&'a str),
}

/// A paragraph's runs cut at its display formulas, or `None` when it has
/// none (the common case renders as one text element, as before). Whitespace
/// left at a cut — the soft breaks around a `$$` on its own line — is
/// dropped, and a prose piece with nothing else left vanishes.
fn paragraph_segments(runs: &[InlineRun]) -> Option<Vec<Segment<'_>>> {
    if !runs
        .iter()
        .any(|run| run.style.math == Some(MathKind::Display))
    {
        return None;
    }
    fn flush<'a>(out: &mut Vec<Segment<'a>>, prose: &mut Vec<InlineRun>) {
        let mut runs = std::mem::take(prose);
        if let Some(first) = runs.first_mut()
            && first.style.math.is_none()
        {
            first.text = first.text.trim_start().to_string();
        }
        if let Some(last) = runs.last_mut()
            && last.style.math.is_none()
        {
            last.text = last.text.trim_end().to_string();
        }
        runs.retain(|run| !run.text.is_empty());
        if !runs.is_empty() {
            out.push(Segment::Prose(runs));
        }
    }
    let mut out = Vec::new();
    let mut prose = Vec::new();
    for run in runs {
        if run.style.math == Some(MathKind::Display) {
            flush(&mut out, &mut prose);
            out.push(Segment::Display(&run.text));
        } else {
            prose.push(run.clone());
        }
    }
    flush(&mut out, &mut prose);
    Some(out)
}

/// A display formula on its own row, centered; a formula wider than the
/// column scrolls sideways like a code block. It is one text element whose
/// single line is as tall as the formula, so it selects and copies (as its
/// `$$` source) with the prose around it. TeX RaTeX cannot typeset shows as
/// a `latex` code block instead.
fn render_display_math(tex: &str, ctx: BlockCtx, window: &Window) -> AnyElement {
    let BlockCtx {
        top_ix,
        ix,
        opts,
        theme,
    } = ctx;
    let Some(metrics) = math::metrics(tex, MathKind::Display) else {
        return render_code_block(Some("latex"), tex.trim(), ctx, None);
    };
    let size = theme.markdown.body_size;
    let em_px = size * math::MATH_SCALE;
    let line_height = ((metrics.height + metrics.depth) * em_px + 2.0 * math::DISPLAY_PAD_Y)
        .max(theme.markdown.body_line_height);
    let runs = [InlineRun {
        text: tex.to_string(),
        style: InlineStyle {
            math: Some(MathKind::Display),
            ..InlineStyle::default()
        },
    }];
    let env = MathEnv::new(window, theme, size);
    let flat = flatten_cached(
        &runs,
        FontWeight::NORMAL,
        size,
        top_ix,
        ix,
        opts,
        theme,
        Some(&env),
    );
    let scroll_id: SharedString = format!("{}-math{ix}", opts.row_key).into();
    horizontal_scroller(scroll_id)
        .w_full()
        .flex()
        .flex_row()
        .child(
            // Auto margins center a narrow formula and collapse to zero for
            // a wide one, so its left edge stays reachable by scrolling.
            div()
                .mx_auto()
                .flex_none()
                .text_size(px(size))
                .line_height(px(line_height))
                .child(flat_text_element(&flat, ix, opts, theme)),
        )
        .into_any_element()
}

/// Tight monochrome heading scale (zeron: h2 ≈ 16px semibold; headings step
/// down quickly toward body size).
fn heading_metrics(level: u8) -> (f32, f32) {
    match level {
        1 => (19.0, 27.0),
        2 => (16.0, 24.0),
        3 => (15.0, 22.0),
        _ => (14.0, 22.0),
    }
}

/// Shared per-column table geometry (port of mugen `tableColumns`).
pub struct TableColumns {
    /// Per-column max-content width, padding included.
    pub naturals: Vec<f32>,
    /// Per-column minimum width, padding included = `min(natural, minColumnWidth)`.
    pub minimums: Vec<f32>,
    /// Σ minimums — the width below which the table stops shrinking and scrolls.
    pub min_table_width: f32,
}

/// Resolve column geometry from measured per-column max-content widths
/// (content only — padding is added here, as the source adds `2 * cellPadding`).
pub fn table_columns(content_widths: &[f32]) -> TableColumns {
    let naturals: Vec<f32> = content_widths
        .iter()
        .map(|w| w.max(TABLE_MIN_COLUMN_CONTENT) + 2.0 * TABLE_CELL_PADDING)
        .collect();
    let minimums: Vec<f32> = naturals
        .iter()
        .map(|n| n.min(TABLE_MIN_COLUMN_WIDTH))
        .collect();
    let min_table_width = minimums.iter().sum();
    TableColumns {
        naturals,
        minimums,
        min_table_width,
    }
}

/// Element/cache discriminator for a table cell (row-major under the block ix).
fn table_cell_ix(ix: usize, r: usize, c: usize) -> usize {
    ix * 100_000 + r * 100 + c
}

/// A GFM table — a port of mugen-markdown's `TableBlock` under zeron's md
/// theme (see the `TABLE_*` constants).
///
/// Column widths resolve exactly the way the source's CSS does: each cell is
/// `flex: <max-content> <max-content> 0; min-width: min(max-content, 96px)`,
/// so widths are content-proportional with a readable per-column floor.
/// Naturals come from shaping each cell's runs unwrapped (gpui's line-layout
/// cache makes repeat frames cheap); the flex resolution itself is Taffy's —
/// the same algorithm as the web's. When even the floors no longer fit, the
/// rows overflow the viewport and the table scrolls horizontally instead of
/// crushing every column into per-character wrapping.
fn render_table(
    header: &[Vec<InlineRun>],
    rows: &[Vec<Vec<InlineRun>>],
    align: &[TableAlign],
    ctx: BlockCtx,
    window: &Window,
) -> AnyElement {
    let BlockCtx {
        top_ix,
        ix,
        opts,
        theme,
    } = ctx;
    // Header row first, mirroring the source's `rows` shape (rows may be ragged).
    let all: Vec<&[Vec<InlineRun>]> = std::iter::once(header)
        .filter(|h| !h.is_empty())
        .map(|h| h as &[Vec<InlineRun>])
        .chain(rows.iter().map(|r| r.as_slice()))
        .collect();
    let cols = all.iter().map(|r| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return gpui::Empty.into_any_element();
    }
    let has_header = !header.is_empty();

    // Flatten every cell (cache-aware) and take per-column max-content widths.
    let text_system = window.text_system();
    let mut flats: Vec<Vec<Option<Rc<FlatText>>>> = Vec::with_capacity(all.len());
    let mut content = vec![0.0f32; cols];
    for (r, row) in all.iter().enumerate() {
        let weight = if has_header && r == 0 {
            TABLE_HEADER_WEIGHT
        } else {
            FontWeight::NORMAL
        };
        let mut out: Vec<Option<Rc<FlatText>>> = Vec::with_capacity(cols);
        for (c, natural) in content.iter_mut().enumerate() {
            let Some(runs) = row.get(c) else {
                out.push(None);
                continue;
            };
            let env = has_math(runs).then(|| MathEnv::new(window, theme, theme.markdown.body_size));
            let flat = flatten_cached(
                runs,
                weight,
                theme.markdown.body_size,
                top_ix,
                table_cell_ix(ix, r, c),
                opts,
                theme,
                env.as_ref(),
            );
            if !flat.text.is_empty() {
                // Cell sources are single-line; guard anyway (same byte count,
                // so the runs still cover the text exactly).
                let line: SharedString = if flat.text.contains('\n') {
                    flat.text.replace('\n', " ").into()
                } else {
                    flat.text.clone()
                };
                let width = f32::from(
                    text_system
                        .shape_line(line, px(theme.markdown.body_size), &flat.runs, None)
                        .width(),
                );
                if width > *natural {
                    *natural = width;
                }
            }
            out.push(Some(flat));
        }
        flats.push(out);
    }
    let geo = table_columns(&content);

    // Frameless flat-hairline chrome: 1px rules under the header and between
    // rows are the only paint (`table.gap` = 1, borderColor white@10%); the
    // theme's headerBackground is transparent and its radius 0, so there is no
    // header fill, outer box, or rounding.
    let hairline = theme.hairline(0.10);
    let mut inner = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w(px(geo.min_table_width));
    for (r, row) in flats.iter().enumerate() {
        if r > 0 {
            inner = inner.child(div().flex_none().h(px(TABLE_DIVIDER)).w_full().bg(hairline));
        }
        let mut row_el = div().flex().flex_row();
        for (c, cell_flat) in row.iter().enumerate() {
            let mut cell = div()
                .flex_grow(geo.naturals[c])
                .flex_shrink(geo.naturals[c])
                .flex_basis(px(0.0))
                .min_w(px(geo.minimums[c]))
                .p(px(TABLE_CELL_PADDING))
                .text_size(px(theme.markdown.body_size))
                .line_height(px(theme.markdown.body_line_height));
            cell = match align.get(c).copied().unwrap_or_default() {
                TableAlign::Left => cell,
                TableAlign::Center => cell.text_center(),
                TableAlign::Right => cell.text_right(),
            };
            if let Some(flat) = cell_flat {
                cell = cell.child(on_prose_baseline(
                    flat_text_element(flat, table_cell_ix(ix, r, c), opts, theme),
                    strut_shift(window, theme, flat, theme.markdown.body_size),
                ));
            }
            row_el = row_el.child(cell);
        }
        inner = inner.child(row_el);
    }

    // The horizontal scroller — when the floors exceed the viewport the inner
    // block keeps `min_table_width` and this viewport scrolls it.
    let scroll_id: SharedString = format!("{}-table{ix}", opts.row_key).into();
    horizontal_scroller(scroll_id)
        .w_full()
        .child(inner)
        .into_any_element()
}

thread_local! {
    /// Horizontal offsets of wide blocks, by scroller id. A handle at offset
    /// zero is indistinguishable from a fresh one, so those are pruned.
    static SCROLLERS: RefCell<HashMap<SharedString, gpui::ScrollHandle>> =
        RefCell::new(HashMap::new());
}

fn scroller_handle(id: &SharedString) -> gpui::ScrollHandle {
    SCROLLERS.with(|scrollers| {
        let mut scrollers = scrollers.borrow_mut();
        if scrollers.len() > 256 && !scrollers.contains_key(id) {
            scrollers.retain(|_, handle| handle.offset() != gpui::Point::default());
        }
        scrollers.entry(id.clone()).or_default().clone()
    })
}

/// A wide block (code, diff, table) that scrolls sideways without stealing
/// the transcript's vertical scroll. gpui's `overflow_x_scroll` alone turns a
/// plain wheel into horizontal travel and applies a trackpad's sideways
/// drift while the transcript scrolls too, so the block slid as the page
/// moved. Here a gesture belongs to the block only when it is mostly
/// horizontal, and then the transcript sits it out; otherwise the block's
/// share is undone and only the transcript moves.
pub(super) fn horizontal_scroller(id: SharedString) -> gpui::Stateful<gpui::Div> {
    let handle = scroller_handle(&id);
    let mut scroller = div().id(id).overflow_x_scroll().track_scroll(&handle);
    scroller.style().restrict_scroll_to_axis = Some(true);
    // Runs after gpui's own scroll listener on this element (bubble order is
    // reverse registration), so the offset already includes `delta.x`.
    scroller.on_scroll_wheel(move |event, window, cx| {
        let delta = event.delta.pixel_delta(window.line_height());
        if delta.x.abs() > delta.y.abs() {
            cx.stop_propagation();
        } else if delta.x != px(0.0) {
            let mut offset = handle.offset();
            offset.x -= delta.x;
            handle.set_offset(offset);
        }
    })
}

/// Flattened inline runs: one string, gpui `TextRun`s, clickable link ranges
/// and inline-code ranges (their rounded washes are painted by a canvas UNDER
/// the text — `TextRun::background_color` can only paint square boxes).
/// `text` is a `SharedString` so cached reuse across frames is an Arc clone.
pub struct FlatText {
    pub text: SharedString,
    pub runs: Vec<TextRun>,
    pub links: Vec<(Range<usize>, String)>,
    pub code_ranges: Vec<Range<usize>>,
    /// Formulas, each painted over the glue text at its range.
    pub math: Vec<MathSpan>,
    /// File-reference chips, each a glyph glue then its short label.
    pub refs: Vec<RefSpan>,
    /// What the formulas' ranges copy as (their TeX source) and chips copy
    /// as (the reference as written), in text order; `None` without either.
    /// Built once with the flat text so the selection registry can
    /// recognize an unchanged element by pointer.
    pub copy_sources: Option<CopySources>,
}

/// Byte ranges of a flat text that copy as a different string.
pub type CopySources = std::sync::Arc<[(Range<usize>, String)]>;

/// One file-reference chip in a flat text: its whole range (the
/// [`code_ref::ICON_GLUE`] first, then the label, then
/// [`code_ref::CHIP_TAIL`]) and what it cites.
#[derive(Clone, Debug)]
pub struct RefSpan {
    pub range: Range<usize>,
    pub code_ref: CodeRef,
}

impl RefSpan {
    fn glue(&self) -> Range<usize> {
        self.range.start..self.range.start + code_ref::ICON_GLUE.len()
    }

    /// Where the label (the chip's code text) starts.
    fn name_start(&self) -> usize {
        self.glue().end
    }

    /// The glue and the label: what the chip's box is measured from (its
    /// right padding is [`CHIP_PAD_RIGHT`] past the label, inside the tail).
    fn boxed(&self) -> Range<usize> {
        self.range.start..self.range.end - code_ref::CHIP_TAIL.len()
    }
}

/// One formula in a flat text: its glue placeholder's byte range and width,
/// and what to typeset over it.
#[derive(Clone)]
pub struct MathSpan {
    pub range: Range<usize>,
    pub tex: SharedString,
    pub kind: MathKind,
    pub metrics: MathMetrics,
    /// Math font size, px per em.
    pub em_px: f32,
    /// The glue's actual width (the formula centers in it).
    pub glue_width: f32,
}

/// What flattening a formula needs from the window: the element's text size
/// and its prose font's glue widths at that size.
pub struct MathEnv {
    pub font_size: f32,
    pub glue: GlueWidths,
}

impl MathEnv {
    pub fn new(window: &Window, theme: &Theme, font_size: f32) -> Self {
        thread_local! {
            static GLUE: RefCell<HashMap<(SharedString, u32), GlueWidths>> =
                RefCell::new(HashMap::new());
        }
        let key = (theme.font_sans.clone(), font_size.to_bits());
        let glue = GLUE.with(|cache| {
            if let Some(hit) = cache.borrow().get(&key) {
                return *hit;
            }
            let measure = |c: char| {
                let text: SharedString = c.to_string().into();
                let run = TextRun {
                    len: text.len(),
                    font: font(theme.font_sans.clone()),
                    color: theme.text,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                    font_size: None,
                };
                f32::from(
                    window
                        .text_system()
                        .shape_line(text, px(font_size), &[run], None)
                        .width(),
                )
            };
            let glue = GlueWidths {
                nbsp: measure(math::NBSP),
                narrow: measure(math::NARROW_NBSP),
            };
            let mut cache = cache.borrow_mut();
            if cache.len() > 64 {
                cache.clear();
            }
            cache.insert(key.clone(), glue);
            glue
        });
        Self { font_size, glue }
    }
}

fn has_math(runs: &[InlineRun]) -> bool {
    runs.iter().any(|run| run.style.math.is_some())
}

/// A formula RaTeX cannot typeset reads as inline code of its source, so a
/// typo still shows what the model wrote. Applied identically by the
/// flattener and [`runs_text`], which must agree.
fn settle_math(run: &InlineRun) -> std::borrow::Cow<'_, InlineRun> {
    match run.style.math {
        Some(kind) if math::metrics(&run.text, kind).is_none() => {
            std::borrow::Cow::Owned(InlineRun {
                text: run.text.trim().to_string(),
                style: InlineStyle {
                    code: true,
                    ..InlineStyle::default()
                },
            })
        }
        _ => std::borrow::Cow::Borrowed(run),
    }
}

/// The box behind code set in prose — an inline-code wash and a
/// file-reference chip alike: [`CODE_BOX_EM`] of the code's own size tall
/// (the code runs at [`CODE_SCALE`] of the text), centered on the code text
/// ([`code_box_band`]), [`CODE_BOX_RADIUS`] corners. Paint only: the line
/// height never changes. One height and one radius for both, so they read as
/// the same family; a chip is set apart by its hairline and glyph.
pub const CODE_BOX_EM: f32 = 1.25;
pub const CODE_BOX_RADIUS: f32 = 5.0;
/// Inline code's wash runs this far past its glyphs on each side.
pub const INLINE_CODE_PAD_X: f32 = 4.0;

/// The size code is set at inside text of `font_size`.
pub fn code_size_in(font_size: f32) -> f32 {
    font_size * CODE_SCALE
}

/// Where a code box sits in its line box: `(top, height)`, top measured from
/// the line's top. gpui puts a line's baseline at
/// `(line_height - ascent - descent) / 2 + ascent` (the line's ascent and
/// descent, the largest over its runs); the code's own glyphs span
/// `code_ascent` above and `code_descent` below that baseline, and the box
/// centers on them, [`CODE_BOX_EM`] × `code_size` tall. Kept inside the line
/// box (a line tighter than the box clips it to the line).
pub(crate) fn code_box_band(
    line_height: f32,
    line_metrics: (f32, f32),
    code_metrics: (f32, f32),
    code_size: f32,
) -> (f32, f32) {
    let (ascent, descent) = line_metrics;
    let (code_ascent, code_descent) = code_metrics;
    let baseline = (line_height - ascent - descent) / 2.0 + ascent;
    let center = baseline - (code_ascent - code_descent) / 2.0;
    let height = (code_size * CODE_BOX_EM).min(line_height);
    let top = (center - height / 2.0).clamp(0.0, line_height - height);
    (top, height)
}

/// `rects` (full line boxes, one per visual line, as [`range_rects`] gives
/// them at no inset) narrowed to the code band `(top, height)`.
fn in_band(
    rects: Vec<Bounds<gpui::Pixels>>,
    (top, height): (f32, f32),
) -> Vec<Bounds<gpui::Pixels>> {
    rects
        .into_iter()
        .map(|rect| {
            Bounds::new(
                point(rect.left(), rect.top() + px(top)),
                size(rect.size.width, px(height)),
            )
        })
        .collect()
}
/// A thin visual margin between an inline-code pill and neighboring prose.
/// Layout only: whoever inserts one maps it to nothing in the element's copy
/// sources ([`super::selection::set_copy_sources`]). Shared with the
/// permission card's code segments (`composer::permission_draw`).
pub(crate) const INLINE_CODE_MARGIN: &str = "\u{2009}";

/// Rounded code washes under a laid-out text — inline code in prose, and the
/// permission card's code segments and marks: per range, one quad per visual
/// line, [`INLINE_CODE_PAD_X`] past the glyphs on each side, in the code band
/// ([`code_box_band`]), [`CODE_BOX_RADIUS`] corners. Paint only.
#[derive(Clone)]
pub(crate) struct CodeWashes {
    pub ranges: Vec<Range<usize>>,
    pub color: Hsla,
    /// The code font.
    pub mono: gpui::Font,
    /// The code's size as a share of its line's text size: [`CODE_SCALE`] in
    /// prose; 1.0 where code keeps the text's size (the permission card).
    pub scale: f32,
}

impl CodeWashes {
    /// How far a text these washes paint under is set in from its edge:
    /// [`INLINE_CODE_PAD_X`] when the text starts with a washed range, so
    /// that range's box starts at the text's edge with its padding inside
    /// it, instead of hanging past the edge (the permission card's value
    /// column); 0 otherwise. iOS sets its card's text in the same way
    /// (`InlineCodeText.leadingInset`).
    pub(crate) fn lead_inset(&self) -> f32 {
        if self
            .ranges
            .iter()
            .any(|range| range.start == 0 && !range.is_empty())
        {
            INLINE_CODE_PAD_X
        } else {
            0.0
        }
    }

    pub(crate) fn paint(&self, window: &mut Window, layout: &gpui::TextLayout) {
        for range in &self.ranges {
            let band = code_band_at(window, layout, &self.mono, self.scale, range.start);
            for rect in in_band(range_rects(layout, range, INLINE_CODE_PAD_X, 0.0), band) {
                window.paint_quad(quad(
                    rect,
                    px(CODE_BOX_RADIUS),
                    self.color,
                    px(0.0),
                    gpui::transparent_black(),
                    BorderStyle::default(),
                ));
            }
        }
    }
}

/// The flat TEXT one inline-run sequence renders as — the string half of
/// [`flatten_runs_weighted`], without the fonts/colors a theme would decide.
///
/// In-chat find counts matches over rows the virtualizer has not built (and
/// may never build), so it cannot go through the cached `FlatText`. Keeping
/// this beside the flattener it mirrors — and pinned to it by
/// [`tests::runs_text_matches_the_flattened_text`] — is what makes the
/// offscreen counts and the painted highlights agree.
///
/// A formula's glue is sized by the font, which offscreen counting cannot
/// measure, so it counts as ONE no-break space: the rendered text holds a
/// run of them, and queries do not contain them, so the counts still agree.
///
/// Find runs on the transcript, whose rows show file references as chips,
/// so a reference counts as its chip: the glyph glue and the short label.
pub fn runs_text(runs: &[InlineRun]) -> String {
    let mut text = String::new();
    let mut previous_was_code = None;
    let chips = chip_labels(runs, true);
    for (run, chip) in runs.iter().zip(chips) {
        if run.text.is_empty() {
            continue;
        }
        let run = settle_math(run);
        if previous_was_code.is_some_and(|was_code| was_code != run.style.code) {
            text.push_str(INLINE_CODE_MARGIN);
        }
        if let Some((_, label)) = chip {
            text.push_str(code_ref::ICON_GLUE);
            text.push_str(&label);
            text.push_str(code_ref::CHIP_TAIL);
        } else if run.style.math.is_some() {
            text.push(math::NBSP);
        } else {
            text.push_str(&run.text);
        }
        previous_was_code = Some(run.style.code);
    }
    text
}

/// Per run: the file reference it shows as a chip, with the chip's label,
/// when `chips` is on. Plain inline code only — a code span inside a link
/// stays the link. Labels are decided across the element
/// ([`code_ref::labels`]), which is why this is one pass over all runs.
fn chip_labels(runs: &[InlineRun], chips: bool) -> Vec<Option<(CodeRef, String)>> {
    if !chips {
        return vec![None; runs.len()];
    }
    let found: Vec<Option<CodeRef>> = runs
        .iter()
        .map(|run| {
            (run.style.code && run.style.link.is_none() && run.style.math.is_none())
                .then(|| code_ref::detect(&run.text))
                .flatten()
        })
        .collect();
    let refs: Vec<&CodeRef> = found.iter().flatten().collect();
    let mut labels = code_ref::labels(&refs).into_iter();
    found
        .into_iter()
        .map(|code_ref| {
            let code_ref = code_ref?;
            Some((code_ref, labels.next().unwrap_or_default()))
        })
        .collect()
}

/// Find matches in one block, counted over the same text elements
/// [`render_block`] would produce, in the same document order — so the
/// transcript's per-row totals and the ordinals the painter hands out agree
/// element for element.
pub fn count_block_matches(block: &Block, query: &str) -> usize {
    let cells = |cells: &[Vec<InlineRun>]| -> usize {
        cells
            .iter()
            .map(|runs| crate::markdown::find::count_matches(&runs_text(runs), query))
            .sum()
    };
    match block {
        Block::Paragraph { runs } => match paragraph_segments(runs) {
            None => crate::markdown::find::count_matches(&runs_text(runs), query),
            // Element by element, as the paragraph renders.
            Some(segments) => segments
                .iter()
                .map(|segment| match segment {
                    Segment::Prose(runs) => {
                        crate::markdown::find::count_matches(&runs_text(runs), query)
                    }
                    Segment::Display(_) => 0,
                })
                .sum(),
        },
        Block::Heading { runs, .. } => {
            crate::markdown::find::count_matches(&runs_text(runs), query)
        }
        // A diff fence selects line by line, markers excluded.
        Block::CodeBlock { language, code, .. }
            if super::diff_fence::is_diff_fence(language.as_deref()) =>
        {
            super::diff_fence::count_matches(code, query)
        }
        // A drawn diagram shows no text to find.
        Block::CodeBlock {
            language,
            code,
            closed: true,
        } if super::mermaid::is_mermaid_fence(language.as_deref())
            && super::mermaid::is_drawn(code) =>
        {
            0
        }
        // A fence is ONE selectable text model (see `flatten_code`), so its
        // matches are counted over the raw source, newlines included.
        Block::CodeBlock { code, .. } => crate::markdown::find::count_matches(code, query),
        // The card shows no text of the page's.
        Block::Artifact { .. } => 0,
        Block::BlockQuote { children } => children
            .iter()
            .map(|child| count_block_matches(child, query))
            .sum(),
        Block::List { items, .. } => items
            .iter()
            .flatten()
            .map(|child| count_block_matches(child, query))
            .sum(),
        // Header row first, then the body rows — `render_table`'s order.
        Block::Table { header, rows, .. } => {
            cells(header) + rows.iter().map(|row| cells(row)).sum::<usize>()
        }
        Block::Rule => 0,
        // Captions are not part of the selectable text.
        Block::Image { .. } | Block::FilePreview { .. } => 0,
    }
}

/// Flatten inline runs into shaped-text inputs with an explicit base weight
/// (table headers are 700 per zeron's `table.headerWeight`; strong runs never
/// drop below semibold). Pure given a theme.
#[cfg(test)]
fn flatten_runs_weighted(runs: &[InlineRun], theme: &Theme, base_weight: FontWeight) -> FlatText {
    flatten_runs_math(
        runs,
        theme,
        base_weight,
        theme.markdown.body_size,
        None,
        false,
    )
}

/// [`flatten_runs_weighted`] with formulas: given the window-measured
/// `math` env each formula becomes glue its typeset width wide; without one
/// (nothing to measure with) it reads as inline code of its source. With
/// `chips`, file references in inline code become chips ([`RefSpan`]).
///
/// `font_size` is the size the element's text is set at: inline code and
/// whole chips are sized runs at [`code_size_in`] of it; prose and the thin
/// margins beside code keep the element's size (`font_size: None`).
fn flatten_runs_math(
    runs: &[InlineRun],
    theme: &Theme,
    base_weight: FontWeight,
    font_size: f32,
    math_env: Option<&MathEnv>,
    chips: bool,
) -> FlatText {
    let code_size = Some(px(code_size_in(font_size)));
    let mut text = String::new();
    let mut out: Vec<TextRun> = Vec::with_capacity(runs.len());
    let mut links: Vec<(Range<usize>, String)> = Vec::new();
    let mut code_ranges: Vec<Range<usize>> = Vec::new();
    let mut math_spans: Vec<MathSpan> = Vec::new();
    let mut refs: Vec<RefSpan> = Vec::new();
    let mut copy: Vec<(Range<usize>, String)> = Vec::new();
    let mut previous_was_code = None;
    for (run, chip) in runs.iter().zip(chip_labels(runs, chips)) {
        if run.text.is_empty() {
            continue;
        }
        let mut run = settle_math(run);
        if run.style.math.is_some() && math_env.is_none() {
            run = std::borrow::Cow::Owned(InlineRun {
                text: run.text.trim().to_string(),
                style: InlineStyle {
                    code: true,
                    ..InlineStyle::default()
                },
            });
        }
        let run = run.as_ref();
        // CSS-like separation without making the wash itself larger: a thin
        // space sits outside the code range at each prose/code boundary.
        // Like a CSS margin it is layout only: it copies as nothing.
        if previous_was_code.is_some_and(|was_code| was_code != run.style.code) {
            let at = text.len();
            text.push_str(INLINE_CODE_MARGIN);
            copy.push((at..text.len(), String::new()));
            let mut margin_font = font(theme.font_sans.clone());
            margin_font.weight = base_weight;
            out.push(TextRun {
                len: INLINE_CODE_MARGIN.len(),
                font: margin_font,
                color: theme.text,
                background_color: None,
                underline: None,
                strikethrough: None,
                font_size: None,
            });
        }
        if let Some((code_ref, label)) = chip {
            // The chip: glyph glue, the short label in the code font, its
            // line suffix muted, the tail. It copies as the reference as
            // written. The glue and tail are spaces: their fonts only set
            // the room they leave for the glyph and the padding. The whole
            // chip is set at the code size, so it scales as one piece.
            let start = text.len();
            let style = ChipStyle::new(theme, 0.0);
            let mut f = theme.mono();
            f.weight = chip_weight(base_weight, run.style.bold);
            let mut sans = font(theme.font_sans.clone());
            sans.weight = f.weight;
            let suffix = code_ref.line_suffix();
            let name = label.strip_suffix(suffix.as_str()).unwrap_or(&label);
            let parts = [
                (code_ref::ICON_GLUE_MONO, &f, style.name),
                (code_ref::ICON_GLUE_SANS, &sans, style.name),
                (name, &f, style.name),
                (&label[name.len()..], &f, style.suffix),
                (code_ref::CHIP_TAIL, &sans, style.name),
            ];
            for (part, part_font, color) in parts {
                if part.is_empty() {
                    continue;
                }
                text.push_str(part);
                out.push(TextRun {
                    len: part.len(),
                    font: part_font.clone(),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                    font_size: code_size,
                });
            }
            copy.push((start..text.len(), run.text.to_string()));
            refs.push(RefSpan {
                range: start..text.len(),
                code_ref,
            });
            previous_was_code = Some(true);
            continue;
        }
        if let (Some(kind), Some(env)) = (run.style.math, math_env)
            && let Some(metrics) = math::metrics(&run.text, kind)
        {
            let em_px = env.font_size * math::MATH_SCALE;
            let (glue, glue_width) = math::glue(metrics.width * em_px, env.glue);
            let start = text.len();
            text.push_str(&glue);
            // Plain prose font: the glue widths were measured in it.
            out.push(TextRun {
                len: glue.len(),
                font: font(theme.font_sans.clone()),
                color: theme.text,
                background_color: None,
                underline: None,
                strikethrough: None,
                font_size: None,
            });
            math_spans.push(MathSpan {
                range: start..text.len(),
                tex: run.text.clone().into(),
                kind,
                metrics,
                em_px,
                glue_width,
            });
            previous_was_code = Some(false);
            continue;
        }
        let start = text.len();
        text.push_str(&run.text);
        let mut f = if run.style.code {
            theme.mono()
        } else {
            font(theme.font_sans.clone())
        };
        f.weight = if run.style.bold && base_weight.0 < FontWeight::SEMIBOLD.0 {
            FontWeight::SEMIBOLD
        } else {
            base_weight
        };
        f.style = if run.style.italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        };
        // Monochrome by default; a scoped chat theme may override link color.
        let is_link = run.style.link.is_some();
        // Inline code reads in the body ink too (see `inline_code_text`); its
        // face, size and wash set it apart.
        let color = if run.style.code {
            inline_code_text(theme)
        } else if run
            .style
            .link
            .as_deref()
            .is_some_and(super::git_ref::is_ref_link)
        {
            // A detected reference reads in the body ink: neutral, never
            // the accent a chat theme gives links.
            theme.text
        } else if is_link {
            theme.markdown_link.unwrap_or(theme.text)
        } else {
            theme.text
        };
        if run.style.code {
            // Merge adjacent code runs into one wash box (like links below).
            match code_ranges.last_mut() {
                Some(range) if range.end == start => range.end = text.len(),
                _ => code_ranges.push(start..text.len()),
            }
        }
        if let Some(url) = &run.style.link {
            // A still-streaming link (mend.rs sentinel) keeps link styling —
            // so the URL's completion changes nothing visually — but is not
            // clickable until the real destination exists.
            if url != super::mend::PENDING_LINK_URL {
                // Merge adjacent runs of the same link into one clickable range.
                match links.last_mut() {
                    Some((range, last_url)) if range.end == start && last_url == url => {
                        range.end = text.len();
                    }
                    _ => links.push((start..text.len(), url.clone())),
                }
            }
        }
        out.push(TextRun {
            len: run.text.len(),
            font: f,
            color,
            // Inline code's wash is painted as ROUNDED quads by the canvas
            // underlay (`code_wash_underlay`) — a run background here could
            // only be a square box.
            background_color: None,
            underline: is_link.then_some(UnderlineStyle {
                color: Some(theme.markdown_link.unwrap_or(theme.text_muted)),
                thickness: px(1.0),
                wavy: false,
            }),
            strikethrough: run.style.strikethrough.then_some(gpui::StrikethroughStyle {
                thickness: px(1.0),
                color: Some(theme.text_muted),
            }),
            font_size: if run.style.code { code_size } else { None },
        });
        previous_was_code = Some(run.style.code);
    }
    copy.extend(
        math_spans
            .iter()
            .map(|span| (span.range.clone(), math::copy_source(&span.tex, span.kind))),
    );
    copy.sort_by_key(|(range, _)| range.start);
    FlatText {
        text: text.into(),
        runs: out,
        links,
        code_ranges,
        copy_sources: (!copy.is_empty()).then(|| copy.into()),
        math: math_spans,
        refs,
    }
}

/// Flatten through the cross-frame cache when one is wired: settled blocks
/// reuse text + runs untouched (O(1) per block per frame); only blocks the
/// incremental parser invalidated rebuild.
#[allow(clippy::too_many_arguments)]
fn flatten_cached(
    runs: &[InlineRun],
    base_weight: FontWeight,
    font_size: f32,
    top_ix: usize,
    ix: usize,
    opts: &RenderOptions,
    theme: &Theme,
    math_env: Option<&MathEnv>,
) -> Rc<FlatText> {
    let chips = opts.code_refs.is_some();
    let git_refs = opts
        .git_refs
        .as_ref()
        .map(|ui| ui.unresolved.borrow().revision());
    let build = || {
        let linked = opts.git_refs.as_ref().and_then(|ui| {
            let unresolved = ui.unresolved.borrow();
            super::git_ref::linkify(runs, &|git_ref| unresolved.hides(git_ref))
        });
        Rc::new(flatten_runs_math(
            linked.as_deref().unwrap_or(runs),
            theme,
            base_weight,
            font_size,
            math_env,
            chips,
        ))
    };
    match &opts.cache {
        Some(cache) => {
            let mut cache = cache.borrow_mut();
            cache.sync_palette(theme);
            if cache.git_refs != git_refs {
                cache.clear();
                cache.git_refs = git_refs;
            }
            cache
                .flats
                .entry((opts.row_key.clone(), top_ix, ix))
                .or_insert_with(build)
                .clone()
        }
        None => build(),
    }
}

/// Veiled, clickable text for a flattened block (no sizing wrapper).
fn flat_text_element(
    flat: &FlatText,
    ix: usize,
    opts: &RenderOptions,
    theme: &Theme,
) -> AnyElement {
    // Streaming veil: opacity-only recolor of the runs covering newly appended
    // chunks. Same text, same fonts, same lengths — layout is untouched.
    // Settled elements return no spans and reuse the cached runs unsplit.
    let text_runs = match &opts.veil {
        Some(veil) => {
            let spans = veil.borrow_mut().advance(ix, &flat.text, opts.now);
            apply_veil(flat.runs.clone(), &spans)
        }
        None => flat.runs.clone(),
    };
    let sel_key: std::sync::Arc<str> = format!("{}-t{ix}", opts.row_key).into();
    let chip_ui = opts.code_refs.clone().filter(|_| !flat.refs.is_empty());
    if opts.justify
        && opts.veil.is_none()
        && opts.selection.is_none()
        && flat.math.is_empty()
        && chip_ui.is_none()
        && opts.git_refs.is_none()
    {
        let handler = opts.link.clone();
        let on_link: super::justified::LinkClick = Rc::new(move |url, window, cx| {
            if !handler.as_ref().is_some_and(|take| take(url, window, cx)) {
                crate::markdown::session_link::open_link(url, window, cx);
            }
        });
        return super::justified::JustifiedText::new(flat.text.clone(), Some(text_runs))
            .code(super::justified::CodeWash {
                ranges: flat.code_ranges.clone(),
                color: inline_code_wash(theme),
                radius: CODE_BOX_RADIUS,
                pad_x: INLINE_CODE_PAD_X,
                font: theme.mono(),
            })
            .links(flat.links.clone(), on_link)
            .into_any_element();
    }
    let styled = StyledText::new(flat.text.clone()).with_runs(text_runs);
    let layout = styled.layout().clone();
    let text_el: AnyElement = if flat.links.is_empty() && chip_ui.is_none() {
        styled.into_any_element()
    } else {
        // Links first, then chips: a click index past the links is a chip.
        let (mut ranges, urls): (Vec<_>, Vec<_>) = flat.links.iter().cloned().unzip();
        let link_count = ranges.len();
        if chip_ui.is_some() {
            ranges.extend(flat.refs.iter().map(|chip| chip.range.clone()));
        }
        let id: SharedString = format!("{}-t{ix}", opts.row_key).into();
        let handler = opts.link.clone();
        let scope = opts.scope;
        let git_click = opts.git_refs.clone().map(|ui| {
            let (key, row_key, layout, ranges) = (
                sel_key.clone(),
                opts.row_key.clone(),
                layout.clone(),
                flat.links.clone(),
            );
            move |link_ix: usize, window: &mut Window, cx: &mut gpui::App| -> bool {
                let Some((range, url)) = ranges.get(link_ix) else {
                    return false;
                };
                let Some(git_ref) = super::git_ref::ref_of_link(url) else {
                    return false;
                };
                let spans = super::git_ref::spans(&ranges);
                let ix = spans.iter().position(|(r, _)| r == range).unwrap_or(0);
                let span = (range.clone(), git_ref);
                (ui.on_click)(
                    super::git_ref::hover_for(&key, &row_key, ix, &span, &layout),
                    window,
                    cx,
                );
                true
            }
        });
        let chip_click = chip_ui.clone().map(|ui| {
            let (chips, key, row_key, layout) = (
                flat.refs.clone(),
                sel_key.clone(),
                opts.row_key.clone(),
                layout.clone(),
            );
            move |chip_ix: usize, window: &mut Window, cx: &mut gpui::App| {
                if let Some(chip) = chips.get(chip_ix) {
                    let hover = chip_hover(&key, &row_key, chip_ix, chip, &layout);
                    (ui.on_click)(hover, window, cx);
                }
            }
        });
        InteractiveText::new(id, styled)
            .on_click(ranges, move |clicked_ix, window, cx| {
                // A press that dragged out a selection inside one link or
                // chip selected its text; it is not a click.
                if super::selection::has_selected_text(scope) {
                    return;
                }
                if clicked_ix >= link_count {
                    if let Some(click) = &chip_click {
                        click(clicked_ix - link_count, window, cx);
                    }
                } else if git_click
                    .as_ref()
                    .is_some_and(|click| click(clicked_ix, window, cx))
                {
                } else if let Some(url) = urls.get(clicked_ix)
                    && !handler.as_ref().is_some_and(|take| take(url, window, cx))
                {
                    crate::markdown::session_link::open_link(url, window, cx);
                }
            })
            .into_any_element()
    };
    // Underlay canvas: inline-code washes + the selection wash, painted
    // BEFORE the text (earlier sibling ⇒ underneath), reading glyph geometry
    // from the text's own layout handle. Pure paint — never in layout. The
    // same paint pass re-registers the frame-scoped window mouse listeners
    // that drive text selection (see markdown/selection.rs).
    let chips = flat.refs.clone();
    let chip_theme = theme.clone();
    let chip_overlay = chip_ui.map(|ui| {
        chip_hover_overlay(
            ui,
            opts.scope,
            sel_key.clone(),
            opts.row_key.clone(),
            flat.refs.clone(),
            layout.clone(),
        )
    });
    let git_overlay = opts.git_refs.clone().and_then(|ui| {
        let spans = super::git_ref::spans(&flat.links);
        (!spans.is_empty()).then(|| {
            super::git_ref::hover_overlay(
                ui,
                opts.scope,
                sel_key.clone(),
                opts.row_key.clone(),
                spans,
                layout.clone(),
            )
        })
    });
    let washes = CodeWashes {
        ranges: flat.code_ranges.clone(),
        color: inline_code_wash(theme),
        mono: theme.mono(),
        scale: CODE_SCALE,
    };
    let flat_text = flat.text.clone();
    let mono = theme.mono();
    let sel_wash = selection_wash(theme);
    let selection = opts.selection.clone();
    let scope = opts.scope;
    // In-chat find: resolved while the element is BUILT, not painted — build
    // order is document order, which is what makes each match's ordinal within
    // its row line up with the transcript's offscreen counts.
    let find_hits = crate::markdown::find::element_matches(
        scope,
        super::selection::row_of_key(&sel_key),
        &flat.text,
    );
    let find_washes = find_wash(theme);
    let math_spans = flat.math.clone();
    let math_color = theme.text;
    let copy_sources = flat.copy_sources.clone();
    let underlay_key = sel_key.clone();
    let underlay = canvas(
        |_, _, _| (),
        move |_, _, window, cx| {
            washes.paint(window, &layout);
            if !chips.is_empty() {
                let scale = window.scale_factor();
                for (chip_ix, chip) in chips.iter().enumerate() {
                    let t = crate::kit::motion::hover_t(&chip_fade_key(&underlay_key, chip_ix));
                    let style = ChipStyle::new(&chip_theme, t);
                    let band = code_band_at(window, &layout, &mono, CODE_SCALE, chip.name_start());
                    let lines = in_band(range_rects(&layout, &chip.boxed(), 0.0, 0.0), band);
                    for rect in chip_boxes(&lines, scale) {
                        window.paint_quad(quad(
                            rect,
                            px(CODE_BOX_RADIUS),
                            style.wash,
                            px(1.0),
                            style.hairline,
                            BorderStyle::default(),
                        ));
                    }
                    paint_chip_glyph(window, cx, &layout, chip, band, style.glyph);
                }
            }
            // Under the selection wash below: a drag over a hit must still
            // read as selected.
            paint_find_hits(window, &layout, &find_hits, find_washes);
            if let Some(range) = super::selection::wash_range(scope, &sel_key) {
                for rect in range_rects(&layout, &range, 0.0, 0.0) {
                    window.paint_quad(quad(
                        rect,
                        px(0.0),
                        sel_wash,
                        px(0.0),
                        gpui::transparent_black(),
                        BorderStyle::default(),
                    ));
                }
            }
            // Formulas over their glue, above the washes like glyphs are.
            for span in &math_spans {
                paint_math(window, cx, &layout, span, math_color);
            }
            if let Some(sources) = &copy_sources {
                super::selection::set_copy_sources(&sel_key, &flat_text, sources.clone());
            }
            // Register this element into the frame's document-ordered
            // registry (paint order IS document order), then the frame's
            // mouse listeners.
            REGISTRY.with(|r| {
                r.borrow_mut().entry(scope).or_default().push(RegEntry {
                    key: sel_key.clone(),
                    text: flat_text.clone(),
                    layout: layout.clone(),
                })
            });
            register_selection_listeners(window, scope, &sel_key, &flat_text, &layout, selection);
        },
    )
    .absolute()
    .size_full();
    div()
        .relative()
        .child(underlay)
        .child(text_el)
        .children(chip_overlay)
        .children(git_overlay)
        .into_any_element()
}

/// File-reference chip padding, in px at any text size: the box's edge to
/// the file glyph's box on the left, and the label's end to its edge on the
/// right. The box itself is the inline-code box ([`CODE_BOX_EM`] of the code
/// size, centered on the label, [`CODE_BOX_RADIUS`] corners), so a chip never
/// changes the line height.
pub const CHIP_PAD_LEFT: f32 = 4.0;
pub const CHIP_PAD_RIGHT: f32 = 5.0;
/// Where a chip that is wider than its line breaks: the padding on the
/// broken edges of its line fragments.
const CHIP_PAD_WRAP: f32 = 3.0;
/// The file glyph's side, in em of the chip's (code) size: a little under
/// the box's height, so the glyph's outline clears the hairline.
const CHIP_GLYPH_EM: f32 = 0.9;

/// Chip ink alphas `(rest, hover)`: the same numbers on both themes, black
/// ink on light and white ink on dark. Exact alphas, not [`Theme::ink`] /
/// [`Theme::hairline`], whose light-theme scaling would move them.
const CHIP_WASH_ALPHA: (f32, f32) = (0.03, 0.06);
const CHIP_HAIRLINE_ALPHA: (f32, f32) = (0.08, 0.15);

/// A chip's paint, at hover progress `t` (0 at rest, 1 hovered; the
/// pointer's hover fades between them, see [`chip_fade_key`]): a quiet
/// neutral wash with a hairline edge that deepens under the pointer, the
/// name in the body ink, the glyph and the line suffix muted. Never the
/// inline-code green or the accent, so file references read apart from
/// identifiers without shouting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ChipStyle {
    pub wash: Hsla,
    pub hairline: Hsla,
    pub glyph: Hsla,
    pub name: Hsla,
    pub suffix: Hsla,
}

impl ChipStyle {
    pub fn new(theme: &Theme, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let ink = |(rest, hover): (f32, f32)| {
            let alpha = crate::kit::motion::lerp(rest, hover, t);
            match theme.appearance {
                crate::kit::theme::Appearance::Dark => gpui::hsla(0.0, 0.0, 1.0, alpha),
                crate::kit::theme::Appearance::Light => gpui::hsla(0.0, 0.0, 0.0, alpha),
            }
        };
        Self {
            wash: ink(CHIP_WASH_ALPHA),
            hairline: ink(CHIP_HAIRLINE_ALPHA),
            glyph: theme.text_muted,
            name: theme.text,
            suffix: theme.text_muted,
        }
    }
}

/// A chip label's weight: medium in prose, semibold in bold text, never
/// lighter than the block's own (a heading's).
pub(crate) fn chip_weight(base: FontWeight, bold: bool) -> FontWeight {
    let floor = if bold {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::MEDIUM
    };
    if base.0 < floor.0 { floor } else { base }
}

/// The code band ([`code_box_band`]) of the visual line holding byte `ix`
/// of a laid-out text: the line's own ascent and descent place its baseline,
/// the code font's at the code size (`scale` of the line's text size) place
/// the code on it.
fn code_band_at(
    window: &Window,
    layout: &gpui::TextLayout,
    mono: &gpui::Font,
    scale: f32,
    ix: usize,
) -> (f32, f32) {
    let line_height = f32::from(layout.line_height());
    let Some(line) = layout.line_layout_for_index(ix) else {
        return (0.0, line_height);
    };
    let line = &line.unwrapped_layout;
    let code_size = f32::from(line.font_size) * scale;
    let system = window.text_system();
    let font_id = system.resolve_font(mono);
    code_box_band(
        line_height,
        (f32::from(line.ascent), f32::from(line.descent)),
        (
            f32::from(system.ascent(font_id, px(code_size))),
            // Font metrics give the descent as a negative distance.
            f32::from(system.descent(font_id, px(code_size))).abs(),
        ),
        code_size,
    )
}

/// The hover-fade key of a text element's `chip_ix`-th chip.
fn chip_fade_key(key: &str, chip_ix: usize) -> String {
    format!("chip:{key}#{chip_ix}")
}

/// A chip's boxes from the line rects of its glue and label
/// ([`RefSpan::boxed`], one rect per visual line): rects on the same line
/// merge into one, the last line's box runs [`CHIP_PAD_RIGHT`] past the
/// label, and edges where the chip breaks across lines get
/// [`CHIP_PAD_WRAP`]. The glue already holds the left padding. Edges snap to
/// device pixels (`scale` per px) so the hairline stays crisp.
pub(crate) fn chip_boxes(lines: &[Bounds<gpui::Pixels>], scale: f32) -> Vec<Bounds<gpui::Pixels>> {
    let mut rows: Vec<Bounds<gpui::Pixels>> = Vec::with_capacity(lines.len());
    for rect in lines {
        match rows.last_mut() {
            Some(row) if row.top() == rect.top() => *row = row.union(rect),
            _ => rows.push(*rect),
        }
    }
    let last = rows.len().saturating_sub(1);
    let snap = |v: gpui::Pixels| px((f32::from(v) * scale).round() / scale);
    rows.iter()
        .enumerate()
        .map(|(ix, row)| {
            let left = row.left() - px(if ix == 0 { 0.0 } else { CHIP_PAD_WRAP });
            let right = row.right()
                + px(if ix == last {
                    CHIP_PAD_RIGHT
                } else {
                    CHIP_PAD_WRAP
                });
            let (left, right) = (snap(left), snap(right));
            let (top, bottom) = (snap(row.top()), snap(row.bottom()));
            Bounds::new(point(left, top), size(right - left, bottom - top))
        })
        .collect()
}

/// The file glyph over a chip's leading glue, [`CHIP_PAD_LEFT`] in from the
/// chip's edge and centered on the chip's box (`band`, see
/// [`code_box_band`]), so on the label.
fn paint_chip_glyph(
    window: &mut Window,
    cx: &mut gpui::App,
    layout: &gpui::TextLayout,
    chip: &RefSpan,
    band: (f32, f32),
    color: Hsla,
) {
    let Some(rect) = range_rects(layout, &chip.glue(), 0.0, 0.0)
        .into_iter()
        .next()
    else {
        return;
    };
    let font_size = layout
        .line_layout_for_index(chip.range.start)
        .map_or(13.0, |line| f32::from(line.unwrapped_layout.font_size));
    let room = f32::from(rect.size.width) - CHIP_PAD_LEFT;
    let side = (code_size_in(font_size) * CHIP_GLYPH_EM)
        .min(room)
        .max(0.0)
        .round();
    let scale = window.scale_factor();
    let snap = |v: f32| (v * scale).round() / scale;
    let (band_top, band_height) = band;
    let origin = point(
        px(snap(f32::from(rect.left()) + CHIP_PAD_LEFT)),
        px(snap(
            f32::from(rect.top()) + band_top + (band_height - side) / 2.0,
        )),
    );
    let _ = window.paint_svg(
        Bounds::new(origin, size(px(side), px(side))),
        crate::kit::icons::DOCUMENT.into(),
        None,
        gpui::TransformationMatrix::unit(),
        color,
        cx,
    );
}

thread_local! {
    /// The chip under the pointer: `(scope, element key, chip index)`. Set
    /// by the hover overlays' mouse listeners, read by the washes.
    static HOVERED_CHIP: RefCell<Option<(super::selection::SelectionScope, std::sync::Arc<str>, usize)>> =
        const { RefCell::new(None) };
}

/// Move the hovered chip to `next` (`None`: no chip), fading the chip it
/// leaves back to rest and the one it enters up to its hover paint.
fn set_hovered_chip(
    next: Option<(super::selection::SelectionScope, std::sync::Arc<str>, usize)>,
    reduced: bool,
) {
    let previous = HOVERED_CHIP.with(|hovered| hovered.replace(next.clone()));
    if previous == next {
        return;
    }
    if let Some((_, key, chip_ix)) = previous {
        crate::kit::motion::set_hover(&chip_fade_key(&key, chip_ix), false, reduced);
    }
    if let Some((_, key, chip_ix)) = next {
        crate::kit::motion::set_hover(&chip_fade_key(&key, chip_ix), true, reduced);
    }
}

fn hovered_chip(scope: super::selection::SelectionScope, key: &str) -> Option<usize> {
    HOVERED_CHIP.with(|hovered| match &*hovered.borrow() {
        Some((s, k, ix)) if *s == scope && k.as_ref() == key => Some(*ix),
        _ => None,
    })
}

fn chip_hover(
    key: &str,
    row_key: &SharedString,
    chip_ix: usize,
    chip: &RefSpan,
    layout: &gpui::TextLayout,
) -> CodeRefHover {
    let anchor = chip_hit_rects(layout, chip, 1.0)
        .into_iter()
        .next()
        .unwrap_or_default();
    CodeRefHover {
        key: format!("{key}#{chip_ix}").into(),
        row_key: row_key.clone(),
        code_ref: chip.code_ref.clone(),
        anchor,
    }
}

/// An invisible layer over a text element's chips that reports which chip
/// the pointer is on. It sits after the text so the text is laid out when
/// it inserts one hitbox per chip line; hitboxes, unlike raw bounds, know
/// when something floats over the chip (the composer over the transcript's
/// foot, a popover). A drag never hovers: it is selecting text.
fn chip_hover_overlay(
    ui: CodeRefUi,
    scope: super::selection::SelectionScope,
    key: std::sync::Arc<str>,
    row_key: SharedString,
    chips: Vec<RefSpan>,
    layout: gpui::TextLayout,
) -> impl IntoElement {
    let hit_layout = layout.clone();
    let hit_chips = chips.clone();
    canvas(
        move |_, window, _| {
            hit_chips
                .iter()
                .map(|chip| {
                    chip_hit_rects(&hit_layout, chip, window.scale_factor())
                        .into_iter()
                        .map(|rect| window.insert_hitbox(rect, gpui::HitboxBehavior::Normal))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        },
        move |_, hitboxes, window, _| {
            window.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Bubble {
                    return;
                }
                let over = if e.dragging() {
                    None
                } else {
                    hitboxes
                        .iter()
                        .position(|lines| lines.iter().any(|hitbox| hitbox.is_hovered(window)))
                };
                let current = hovered_chip(scope, &key);
                if over == current {
                    return;
                }
                let reduced = crate::kit::motion::reduced_motion(cx);
                match over {
                    Some(chip_ix) => {
                        set_hovered_chip(Some((scope, key.clone(), chip_ix)), reduced);
                        let hover = chip_hover(&key, &row_key, chip_ix, &chips[chip_ix], &layout);
                        (ui.on_hover)(Some(hover), window, cx);
                    }
                    // Only the element that held the hover gives it up: a
                    // move straight onto another element's chip is that
                    // element's enter.
                    None => {
                        set_hovered_chip(None, reduced);
                        (ui.on_hover)(None, window, cx);
                    }
                }
                window.refresh();
            });
        },
    )
    .absolute()
    .size_full()
}

/// Forget the hovered chip of `scope` — the surface's preview closed over
/// it, or it scrolled away under a still pointer.
pub fn clear_chip_hover(scope: super::selection::SelectionScope, reduced: bool) {
    let held = HOVERED_CHIP.with(|hovered| {
        hovered
            .borrow()
            .as_ref()
            .is_some_and(|(s, _, _)| *s == scope)
    });
    if held {
        set_hovered_chip(None, reduced);
    }
}

/// Where a chip takes the pointer: its boxes ([`chip_boxes`]) at the full
/// line height, so the gap above and below the outline still hovers.
fn chip_hit_rects(
    layout: &gpui::TextLayout,
    chip: &RefSpan,
    scale: f32,
) -> Vec<Bounds<gpui::Pixels>> {
    chip_boxes(&range_rects(layout, &chip.boxed(), 0.0, 0.0), scale)
}

/// Paint one formula over its glue. Inline math sits on the text baseline
/// (the line's own ascent/descent place it, as gpui places glyphs); display
/// math centers in its element's single, formula-tall line. The raster is
/// pixel-snapped so its device pixels land 1:1.
fn paint_math(
    window: &mut Window,
    cx: &mut gpui::App,
    layout: &gpui::TextLayout,
    span: &MathSpan,
    color: Hsla,
) {
    let Some(rect) = range_rects(layout, &span.range, 0.0, 0.0)
        .into_iter()
        .next()
    else {
        return;
    };
    let scale = window.scale_factor();
    let mut evicted = Vec::new();
    let raster = math::raster(&span.tex, span.kind, span.em_px, scale, color, &mut evicted);
    for image in evicted {
        cx.drop_image(image, Some(window));
    }
    let Some(raster) = raster else {
        return;
    };
    let line_height = f32::from(layout.line_height());
    let line_top = f32::from(rect.top());
    let ink_width = span.metrics.width * span.em_px;
    let left = f32::from(rect.left()) + (span.glue_width - ink_width) / 2.0 - math::RASTER_PAD;
    let top = match span.kind {
        MathKind::Display => line_top + (line_height - raster.height) / 2.0,
        MathKind::Inline => {
            let Some(line) = layout.line_layout_for_index(span.range.start) else {
                return;
            };
            let ascent = f32::from(line.unwrapped_layout.ascent);
            let descent = f32::from(line.unwrapped_layout.descent);
            let baseline = line_top + (line_height - ascent - descent) / 2.0 + ascent;
            baseline - span.metrics.height * span.em_px - math::RASTER_PAD
        }
    };
    let snap = |v: f32| (v * scale).round() / scale;
    let bounds = Bounds::new(
        point(px(snap(left)), px(snap(top))),
        size(px(raster.width), px(raster.height)),
    );
    let _ = window.paint_image(bounds, gpui::Corners::default(), raster.image, 0, false);
}

/// Selection tint: the accent hue under the glyphs, dark-panel strength.
fn selection_wash(theme: &Theme) -> Hsla {
    theme.accent.opacity(0.35) // indigo-400
}

/// Find tints: `(every match, the active one)`. Amber rather than the accent
/// hue so a highlight never reads as a selection — they can overlap, and the
/// browser/editor convention is worth more here than palette purity.
pub fn find_wash(theme: &Theme) -> (Hsla, Hsla) {
    (theme.warning.opacity(0.22), theme.warning.opacity(0.58))
}

/// Corner radius on a match wash — just enough to read as a marker pen
/// stroke rather than a hard box.
const FIND_RADIUS: f32 = 3.0;
/// The wash extends this far past the glyphs horizontally (the inline-code
/// treatment, halved): a single-word hit needs a little air to read as marked.
const FIND_PAD_X: f32 = 2.0;

/// Paint one element's find matches under its glyphs. `hits` pairs each byte
/// range with whether it is the surface's active match.
pub fn paint_find_hits(
    window: &mut Window,
    layout: &gpui::TextLayout,
    hits: &[(Range<usize>, bool)],
    (match_wash, active_wash): (Hsla, Hsla),
) {
    for (range, is_active) in hits {
        for rect in range_rects(layout, range, FIND_PAD_X, 0.0) {
            window.paint_quad(quad(
                rect,
                px(FIND_RADIUS),
                if *is_active { active_wash } else { match_wash },
                px(0.0),
                gpui::transparent_black(),
                BorderStyle::default(),
            ));
        }
    }
}

/// Selection support for a plain (non-markdown) text element — the user
/// bubble. Paints the selection wash under the glyphs, registers the element
/// into the frame's document-ordered registry (so drags span into adjacent
/// markdown rows and Cmd+C joins in order), and re-registers the mouse
/// listeners. Call from a paint-phase canvas that sits UNDER the text.
pub fn paint_text_selection(
    window: &mut Window,
    scope: super::selection::SelectionScope,
    key: &std::sync::Arc<str>,
    text: &SharedString,
    layout: &gpui::TextLayout,
    theme: &Theme,
    selection: Option<SelectionUi>,
) {
    if let Some(range) = super::selection::wash_range(scope, key) {
        for rect in range_rects(layout, &range, 0.0, 0.0) {
            window.paint_quad(quad(
                rect,
                px(0.0),
                selection_wash(theme),
                px(0.0),
                gpui::transparent_black(),
                BorderStyle::default(),
            ));
        }
    }
    REGISTRY.with(|r| {
        r.borrow_mut().entry(scope).or_default().push(RegEntry {
            key: key.clone(),
            text: text.clone(),
            layout: layout.clone(),
        })
    });
    register_selection_listeners(window, scope, key, text, layout, selection);
}

/// A run of plain text that selects + copies under `scope` as `key`. Font,
/// size and color inherit from the parent div. The surface must paint
/// [`selection_frame_reset`] for `scope` before any of these.
pub fn selectable_plain_text(
    scope: super::selection::SelectionScope,
    key: std::sync::Arc<str>,
    text: SharedString,
    theme: &Theme,
) -> AnyElement {
    let styled = StyledText::new(text.clone());
    let layout = styled.layout().clone();
    let sel_theme = theme.clone();
    let underlay = canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            paint_text_selection(window, scope, &key, &text, &layout, &sel_theme, None);
        },
    )
    .absolute()
    .size_full();
    div()
        .relative()
        .child(underlay)
        .child(styled)
        .into_any_element()
}

/// [`selectable_plain_text`] for an element already built around a styled
/// text (runs, an interactive wrapper): `layout` is that text's layout.
pub fn selectable_element(
    scope: super::selection::SelectionScope,
    key: std::sync::Arc<str>,
    text: SharedString,
    layout: gpui::TextLayout,
    element: AnyElement,
    theme: &Theme,
) -> AnyElement {
    let sel_theme = theme.clone();
    let underlay = canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            paint_text_selection(window, scope, &key, &text, &layout, &sel_theme, None);
        },
    )
    .absolute()
    .size_full();
    div()
        .relative()
        .child(underlay)
        .child(element)
        .into_any_element()
}

/// A text element already built around a styled text (`layout` is that
/// text's) with [`CodeWashes`] painted under it, as inline code is in the
/// transcript; with `select`, it also selects and copies under that scope
/// and key ([`selectable_element`]), `copy` naming ranges that copy as
/// something else (an [`INLINE_CODE_MARGIN`] copies as nothing).
pub(crate) fn code_washed_element(
    text: SharedString,
    layout: gpui::TextLayout,
    element: AnyElement,
    washes: CodeWashes,
    select: Option<(super::selection::SelectionScope, std::sync::Arc<str>)>,
    copy: Option<CopySources>,
    theme: &Theme,
) -> AnyElement {
    if washes.ranges.is_empty() && copy.is_none() {
        return match select {
            Some((scope, key)) => selectable_element(scope, key, text, layout, element, theme),
            None => element,
        };
    }
    let sel_theme = theme.clone();
    let inset = washes.lead_inset();
    let underlay = canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            washes.paint(window, &layout);
            if let Some((scope, key)) = &select {
                if let Some(copy) = &copy {
                    super::selection::set_copy_sources(key, &text, copy.clone());
                }
                paint_text_selection(window, *scope, key, &text, &layout, &sel_theme, None);
            }
        },
    )
    .absolute()
    .size_full();
    // Text that starts with code is set in by the box's padding: the box
    // starts at the column's edge, not 4 px past it.
    div()
        .relative()
        .when(inset > 0.0, |el| el.pl(px(inset)))
        .child(underlay)
        .child(element)
        .into_any_element()
}

/// One painted text element, registered per frame in document order — the
/// continuity model that lets a drag span paragraphs/list items (Zed gets
/// this for free from its single-element markdown; our tree rebuilds it).
struct RegEntry {
    key: std::sync::Arc<str>,
    text: SharedString,
    layout: gpui::TextLayout,
}

thread_local! {
    static REGISTRY: RefCell<
        std::collections::HashMap<super::selection::SelectionScope, Vec<RegEntry>>
    > = RefCell::new(std::collections::HashMap::new());
    /// Whether a surface floating over selectable text took the current
    /// left press ([`shield_selection`]). Every press's capture phase resets
    /// it, before any bubble-phase listener can set or read it.
    static PRESS_SHIELDED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Mark `element` as floating over selectable text (the composer and the
/// find bar over the transcript). The selection listeners only test bounds,
/// and a press inside the element must never start a selection in the text
/// underneath: that text treats the press as one elsewhere and drops its
/// settled selection. Only text painted before the element is affected; its
/// own selectable text (the question card) handles the press first, since
/// bubble order runs front to back.
pub fn shield_selection<E: gpui::InteractiveElement>(element: E) -> E {
    element.on_mouse_down(gpui::MouseButton::Left, |_, _, _| {
        PRESS_SHIELDED.with(|shielded| shielded.set(true));
    })
}

/// A zero-size canvas that clears `scope`'s selection registry — paint it
/// FIRST in the surface's root (before any selectable text), so each frame's
/// registry holds exactly that frame's visible text elements in paint order.
pub fn selection_frame_reset(scope: super::selection::SelectionScope) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, _, _, _| {
            REGISTRY.with(|r| {
                r.borrow_mut().remove(&scope);
            });
        },
    )
    .absolute()
    .w(px(0.0))
    .h(px(0.0))
}

/// `(element index, byte offset)` for a window position: prefer the registered
/// element whose full 2-D bounds contain it, else the nearest bounds. The X
/// dimension matters for tables, whose cells share the same vertical band.
fn registry_point(
    scope: super::selection::SelectionScope,
    position: gpui::Point<gpui::Pixels>,
) -> Option<(usize, usize)> {
    REGISTRY.with(|r| {
        let binding = r.borrow();
        let reg = binding.get(&scope).map_or(&[][..], |v| v.as_slice());
        let mut best: Option<(usize, f32)> = None;
        for (ei, entry) in reg.iter().enumerate() {
            let b = entry.layout.bounds();
            let dx = if position.x < b.left() {
                f32::from(b.left() - position.x)
            } else if position.x > b.right() {
                f32::from(position.x - b.right())
            } else {
                0.0
            };
            let dy = if position.y < b.top() {
                f32::from(b.top() - position.y)
            } else if position.y > b.bottom() {
                f32::from(position.y - b.bottom())
            } else {
                0.0
            };
            let distance_sq = dx * dx + dy * dy;
            if best.is_none_or(|(_, d)| distance_sq < d) {
                best = Some((ei, distance_sq));
            }
            if distance_sq == 0.0 {
                break;
            }
        }
        let (ei, _) = best?;
        let ix = match reg[ei].layout.index_for_position(position) {
            Ok(ix) | Err(ix) => ix,
        };
        Some((ei, ix))
    })
}

/// Current window-space endpoint for a settled selection head. The transcript
/// uses this to keep its floating Comment affordance attached while scrolling,
/// streaming, or resize/reflow moves the underlying text.
pub fn selection_anchor(
    scope: super::selection::SelectionScope,
    key: &str,
    index: usize,
) -> Option<gpui::Point<gpui::Pixels>> {
    REGISTRY.with(|registry| {
        let registry = registry.borrow();
        let entry = registry
            .get(&scope)
            .and_then(|v| v.iter().find(|entry| entry.key.as_ref() == key))?;
        entry
            .layout
            .position_for_index(index)
            .map(|position| position + point(px(0.0), entry.layout.line_height()))
    })
}

/// Resolve the anchor + head into document-ordered spans over the frame's
/// registry and store them; true if the selection changed.
fn resolve_drag(
    scope: super::selection::SelectionScope,
    anchor_key: &str,
    anchor_ix: usize,
    head: (usize, usize),
) -> bool {
    REGISTRY.with(|r| {
        let reg = r.borrow();
        let Some(reg) = reg.get(&scope) else {
            return false;
        };
        let Some(anchor_ei) = reg.iter().position(|e| e.key.as_ref() == anchor_key) else {
            return false; // anchor scrolled out of the frame — keep spans
        };
        let elements: Vec<(&str, &str)> = reg
            .iter()
            .map(|e| (e.key.as_ref(), e.text.as_ref()))
            .collect();
        // The head element under the mouse (falls back to the anchor if the
        // pointer ran past the registry edge — the spans stay valid).
        let head_key: String = reg
            .get(head.0)
            .map(|e| e.key.to_string())
            .unwrap_or_else(|| anchor_key.to_string());
        let spans = if matches!(scope, super::selection::SelectionScope::Changes(_)) {
            super::selection::resolve_line_spans(&elements, (anchor_ei, anchor_ix), head)
        } else {
            super::selection::resolve_spans(&elements, (anchor_ei, anchor_ix), head)
        };
        super::selection::update_drag(scope, &head_key, head.1, spans)
    })
}

/// Register this frame's window-level mouse listeners for one text element's
/// selection (Zed-markdown mechanics: window-level so a drag keeps tracking
/// outside the element's bounds; frame-scoped, so paint re-registers).
/// `selection` threads the surface's Comment-pill callbacks through.
fn register_selection_listeners(
    window: &mut Window,
    scope: super::selection::SelectionScope,
    key: &std::sync::Arc<str>,
    text: &SharedString,
    layout: &gpui::TextLayout,
    selection: Option<SelectionUi>,
) {
    use gpui::{DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent};
    // A long (or horizontally scrolled) line may lay out beyond its column.
    // Only its visible clipped area can start a selection; otherwise a click
    // on the other split-diff column would activate both sides' listeners.
    let visible_bounds = layout.bounds().intersect(&window.content_mask().bounds);
    {
        let (key, text, layout) = (key.clone(), text.clone(), layout.clone());
        let selection = selection.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                PRESS_SHIELDED.with(|shielded| shielded.set(false));
                return;
            }
            if e.button != MouseButton::Left {
                return;
            }
            if visible_bounds.contains(&e.position) && !PRESS_SHIELDED.with(|s| s.get()) {
                let ix = match layout.index_for_position(e.position) {
                    Ok(ix) | Err(ix) => ix,
                };
                match e.click_count {
                    2 => {
                        let range = super::selection::word_range(&text, ix);
                        super::selection::begin_with_span(scope, &key, &text, range);
                    }
                    n if n >= 3 => {
                        super::selection::begin_with_span(scope, &key, &text, 0..text.len());
                    }
                    _ => super::selection::begin(scope, &key, ix),
                }
                if let Some(sel) = &selection {
                    (sel.on_started)(window, cx);
                }
                window.refresh();
            } else if super::selection::clear_if_owner(scope, &key) {
                if let Some(sel) = &selection {
                    (sel.on_cleared)(window, cx);
                }
                window.refresh();
            }
        });
    }
    {
        let key = key.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, _cx| {
            if phase != DispatchPhase::Bubble || !e.dragging() {
                return;
            }
            // Only the anchor element's listener drives the drag.
            let Some(anchor_ix) = super::selection::drag_anchor(scope, &key) else {
                return;
            };
            if super::selection::drag_is_fixed(scope, &key) {
                return;
            }
            let Some(head) = registry_point(scope, e.position) else {
                return;
            };
            if resolve_drag(scope, &key, anchor_ix, head) {
                window.refresh();
            }
        });
    }
    {
        let key = key.clone();
        let selection = selection.clone();
        window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            // Mouse-up can arrive without a final MouseMove. Resolve its exact
            // point once more for a simple drag so the release glyph/row is
            // included. Fixed double/triple-click spans stay intact.
            if !super::selection::drag_is_fixed(scope, &key)
                && let Some(anchor_ix) = super::selection::drag_anchor(scope, &key)
                && let Some(head) = registry_point(scope, e.position)
            {
                resolve_drag(scope, &key, anchor_ix, head);
            }
            if let Some(snapshot) = super::selection::end_drag(scope, &key) {
                // X11 middle-click paste parity (Zed does the same).
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                cx.write_to_primary(gpui::ClipboardItem::new_string(snapshot.text.clone()));
                if let Some(sel) = &selection {
                    (sel.on_settled)(snapshot, e.position, window, cx);
                }
            }
        });
    }
}

/// The wash boxes for one byte range: one box per visual line the range
/// covers (soft wraps split it), in window coordinates from the laid-out
/// text's own geometry. `pad_x` overhangs the box horizontally (inline code);
/// `inset_y` shrinks it vertically — both 0 for a selection wash, which wants
/// full-line-height boxes that tile seamlessly across wrapped rows.
pub fn range_rects(
    layout: &gpui::TextLayout,
    range: &Range<usize>,
    pad_x: f32,
    inset_y: f32,
) -> Vec<Bounds<gpui::Pixels>> {
    range_rects_with_positions(
        layout.bounds(),
        layout.line_height(),
        range,
        pad_x,
        inset_y,
        |ix| layout.position_for_index(ix),
    )
}

/// Split a decorated range into one rectangle per visual line.
///
/// GPUI reports a soft-wrap boundary with upstream affinity: the boundary
/// index is still positioned at the end of the preceding line, while the next
/// byte is positioned on the continuation line. Use that downstream position
/// when the range begins at the boundary, otherwise the first continuation
/// glyph is omitted from the wash/chip background.
fn range_rects_with_positions(
    bounds: Bounds<gpui::Pixels>,
    line_height: gpui::Pixels,
    range: &Range<usize>,
    pad_x: f32,
    inset_y: f32,
    position_for_index: impl Fn(usize) -> Option<gpui::Point<gpui::Pixels>>,
) -> Vec<Bounds<gpui::Pixels>> {
    let mut rects = Vec::new();
    let mut cur = range.start;
    // Walk the range one visual row at a time: find the furthest index that
    // still sits on the current row (binary search over glyph positions).
    let mut guard = 0;
    while cur < range.end && guard < 256 {
        guard += 1;
        let Some(mut p1) = position_for_index(cur) else {
            break;
        };
        // A range that starts exactly at a soft-wrap boundary belongs to the
        // continuation line, not the final pixel of the preceding line.
        if let Some(after) = position_for_index(cur.saturating_add(1))
            && after.y > p1.y
        {
            p1 = gpui::point(bounds.left(), after.y);
        }
        // `seg_end` closes the wash on this row; `next` is the first index on
        // the following row (strict progress even though a row-end index's
        // position still reports the earlier row).
        let (seg_end, next) = match position_for_index(range.end) {
            Some(pe) if pe.y == p1.y => (range.end, range.end),
            _ => {
                // Largest ix on this row (probes stay on char boundaries only
                // at the ends; intermediate probes just need a y).
                let (mut lo, mut hi) = (cur, range.end);
                while hi - lo > 1 {
                    let mid = lo + (hi - lo) / 2;
                    match position_for_index(mid) {
                        Some(pm) if pm.y == p1.y => lo = mid,
                        _ => hi = mid,
                    }
                }
                // Keep the boundary index as the next iteration's start.
                // GPUI gives it upstream affinity, so the next iteration can
                // apply the downstream correction above and include the first
                // glyph on the continuation line.
                (lo, lo)
            }
        };
        if let Some(p2) = position_for_index(seg_end)
            && p2.x > p1.x
        {
            rects.push(Bounds::new(
                point(p1.x - px(pad_x), p1.y + px(inset_y)),
                size(
                    p2.x - p1.x + px(2.0 * pad_x),
                    line_height - px(2.0 * inset_y),
                ),
            ));
        }
        if next <= cur {
            break;
        }
        cur = next;
    }
    rects
}

fn text_element(
    runs: &[InlineRun],
    size: f32,
    line_height: f32,
    bold_default: bool,
    ctx: BlockCtx,
    window: &Window,
) -> AnyElement {
    let BlockCtx {
        top_ix,
        ix,
        opts,
        theme,
    } = ctx;
    let weight = if bold_default {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::NORMAL
    };
    let env = has_math(runs).then(|| MathEnv::new(window, theme, size));
    let flat = flatten_cached(runs, weight, size, top_ix, ix, opts, theme, env.as_ref());
    let inner = on_prose_baseline(
        flat_text_element(&flat, ix, opts, theme),
        strut_shift(window, theme, &flat, size),
    );
    div()
        .text_size(px(size))
        .line_height(px(line_height))
        .child(inner)
        .into_any_element()
}

/// How far down a text element must move to sit on the prose baseline.
///
/// gpui places a line's baseline from the largest ascent and descent among
/// its runs. Text with any run at the element's own size (all prose, and
/// prose beside code) gets the prose's; text made only of code — a list item
/// or table cell that is just `src/main.rs` — has only the smaller code runs,
/// so its baseline would ride higher than its neighbours'. Like CSS's strut,
/// count the prose font at the element's size as if it were there.
fn strut_shift(window: &Window, theme: &Theme, flat: &FlatText, font_size: f32) -> f32 {
    if flat.runs.is_empty() || flat.runs.iter().any(|run| run.font_size.is_none()) {
        return 0.0;
    }
    let system = window.text_system();
    let metrics = |run_font: &gpui::Font, size: f32| {
        let id = system.resolve_font(run_font);
        (
            f32::from(system.ascent(id, px(size))),
            // Font metrics give the descent as a negative distance.
            f32::from(system.descent(id, px(size))).abs(),
        )
    };
    let own = flat.runs.iter().fold((0.0f32, 0.0f32), |(a, d), run| {
        let size = run.font_size.map_or(font_size, f32::from);
        let (ra, rd) = metrics(&run.font, size);
        (a.max(ra), d.max(rd))
    });
    strut_offset(own, metrics(&font(theme.font_sans.clone()), font_size))
}

/// The baseline move [`strut_shift`] makes: from a line laid out with
/// `own` `(ascent, descent)` to one that also holds the prose strut.
pub(crate) fn strut_offset(own: (f32, f32), prose: (f32, f32)) -> f32 {
    let strut = (own.0.max(prose.0), own.1.max(prose.1));
    ((strut.0 - strut.1) - (own.0 - own.1)) / 2.0
}

/// `element`, moved `shift` px down (paint and hit-testing alike, layout
/// untouched) when it needs the prose baseline ([`strut_shift`]).
fn on_prose_baseline(element: AnyElement, shift: f32) -> AnyElement {
    if shift.abs() < 0.01 {
        return element;
    }
    div()
        .relative()
        .top(px(shift))
        .child(element)
        .into_any_element()
}

/// Scoped to fenced blocks: inline code, tool/diff renderers and the installed
/// theme keep their original colors. Neutral syntax tokens use the base code
/// foreground; keywords, strings, comments and other colored tokens do not.
fn code_block_theme(theme: &Theme) -> Theme {
    let mut code = theme.clone();
    if let Some(foreground) = theme.code_block_text {
        code.text = foreground;
        code.syntax.variable = foreground;
        code.syntax.parameter = foreground;
        code.syntax.operator = foreground;
        code.syntax.punctuation = foreground;
    }
    code
}

/// One selectable text model for the entire fence. Syntax spans are line-local,
/// but literal newlines (including blank lines) belong in the model so partial
/// copy/annotations preserve the source rather than joining non-empty rows.
fn flatten_code(code: &str, highlight: CodeHighlight, theme: &Theme) -> FlatText {
    let mono = theme.mono();
    let mut runs = Vec::new();
    for (li, line) in code.split_inclusive('\n').enumerate() {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let spans = highlight
            .and_then(|highlight| highlight.get(li))
            .map(|spans| &spans[..])
            .unwrap_or(&[]);
        runs.extend(runs_for_syntax_line(body, spans, &mono, theme));
        if line.ends_with('\n') {
            runs.extend(runs_for_syntax_line("\n", &[], &mono, theme));
        }
    }
    FlatText {
        text: code.to_owned().into(),
        runs,
        links: Vec::new(),
        code_ranges: Vec::new(),
        math: Vec::new(),
        refs: Vec::new(),
        copy_sources: None,
    }
}

/// A selectable, syntax-colored code excerpt without fence chrome — the
/// file-reference preview's body. `highlight` holds the excerpt's own lines
/// (index 0 is its first line); one text element, so a drag selects across
/// lines and copies the source exactly. Scrolls sideways under `scroll_id`.
pub fn code_excerpt(
    code: &str,
    highlight: CodeHighlight,
    opts: &RenderOptions,
    theme: &Theme,
    scroll_id: SharedString,
) -> gpui::Stateful<gpui::Div> {
    let code_theme = code_block_theme(theme);
    let flat = flatten_code(code, highlight, &code_theme);
    horizontal_scroller(scroll_id)
        .mono(theme)
        .whitespace_nowrap()
        .cursor_text()
        .flex()
        .flex_col()
        .items_start()
        .child(flat_text_element(&flat, 0, opts, &code_theme))
}

pub(super) fn render_code_block(
    language: Option<&str>,
    code: &str,
    ctx: BlockCtx,
    highlight: CodeHighlight,
) -> AnyElement {
    code_block_with_header(language.map(fence_label), code, ctx, highlight, language)
}

/// A code block under a header of the caller's own (or none). `preview` is
/// the fence's language when an HTML or SVG fence offers its Preview.
pub(super) fn code_block_with_header(
    header: Option<AnyElement>,
    code: &str,
    ctx: BlockCtx,
    highlight: CodeHighlight,
    preview: Option<&str>,
) -> AnyElement {
    let BlockCtx {
        top_ix,
        ix,
        opts,
        theme,
    } = ctx;
    let code_theme = code_block_theme(theme);
    // Whole-fence text + runs through the cross-frame cache (validity: code
    // length + highlight slice identity — a fresh highlight Arc re-derives).
    let hl_key = highlight.map_or((0, 0), |h| (h.as_ptr() as usize, h.len()));
    let build = || {
        Rc::new(CachedCode {
            code_len: code.len(),
            hl_key,
            flat: flatten_code(code, highlight, &code_theme),
        })
    };
    let cached: Rc<CachedCode> = match &opts.cache {
        Some(cache) => {
            let mut cache = cache.borrow_mut();
            cache.sync_palette(theme);
            let entry = cache
                .code
                .entry((opts.row_key.clone(), top_ix, ix))
                .or_insert_with(&build);
            if entry.code_len != code.len() || entry.hl_key != hl_key {
                *entry = build();
            }
            entry.clone()
        }
        None => build(),
    };
    // Reuse the paragraph selection underlay, geometry and event listeners.
    // This also applies the streaming veil without changing text or layout.
    let text = flat_text_element(&cached.flat, ix, opts, &code_theme);
    let scroll_id: SharedString = format!("{}-code{ix}", opts.row_key).into();
    // Under a caption (light, no divider) the code follows the label closely.
    let top = if header.is_some() && theme.appearance == crate::kit::theme::Appearance::Light {
        2.0
    } else {
        CODE_PADDING_Y
    };
    fence_frame(ctx, header)
        .child(
            horizontal_scroller(scroll_id)
                .px(px(CODE_PADDING_X))
                .pt(px(top))
                .pb(px(CODE_PADDING_Y))
                .mono(theme)
                .text_size(px(theme.markdown.code_size))
                .line_height(px(theme.markdown.code_line_height))
                .whitespace_nowrap()
                .cursor_text()
                .flex()
                .flex_col()
                // Keep the selectable wrapper at intrinsic text width;
                // stretching it to the viewport hides horizontal overflow.
                .items_start()
                .child(text),
        )
        // Overlay LAST so it paints above the header/body. An HTML fence's
        // Preview sits beside Copy, the pair right-aligned so "Copied"
        // grows leftward.
        .children(match super::artifact::preview_chip(preview, code, ctx) {
            Some(preview) => Some(
                fence_actions()
                    .child(preview)
                    .children(copy_chip(code, ctx))
                    .into_any_element(),
            ),
            None => copy_button(code, ctx),
        })
        .into_any_element()
}

pub(super) fn fence_label(language: &str) -> AnyElement {
    SharedString::from(language.to_string()).into_any_element()
}

/// A fence's chrome: the rounded panel and, when `header` is given, the
/// label strip above the body. Callers add the body, then [`copy_button`].
pub(super) fn fence_frame(ctx: BlockCtx, header: Option<AnyElement>) -> gpui::Div {
    let theme = ctx.theme;
    let chrome_color = theme.code_block_text.unwrap_or(theme.text_muted);
    // Dark keeps its tuned strip (a tone step and a divider under the
    // label); on the light plate the label is a caption over the code, so
    // the block carries one edge, not four layers.
    let strip = theme.appearance == crate::kit::theme::Appearance::Dark;
    div()
        .rounded(px(FENCE_RADIUS))
        // A plate a step above the chat (see `code_block_background`), with
        // the hairline border.
        .bg(code_block_background(theme))
        .border_1()
        .border_color(theme.border)
        .overflow_hidden()
        .relative()
        .when_some(header, |el, header| {
            el.child(
                div()
                    .px(px(CODE_PADDING_X))
                    .py(px(5.0))
                    .when(strip, |el| {
                        el.border_b_1()
                            .border_color(theme.border)
                            // A whisper of tone separation between header
                            // and body.
                            .bg(theme.ink(0.02))
                    })
                    .text_size(px(11.0))
                    .text_color(chrome_color)
                    .child(header),
            )
        })
}

/// Copy affordance (no source counterpart — the original block is
/// header + body only): a small ghost button in the block's top-right,
/// absolutely overlaid so clicking / the "Copied" flash never shifts
/// layout. Sits centered in the header when there is one, floats over the
/// first code line otherwise.
pub(super) fn copy_button(code: &str, ctx: BlockCtx) -> Option<AnyElement> {
    copy_chip(code, ctx).map(|chip| fence_actions().child(chip).into_any_element())
}

/// The overlay row a fence's action chips sit in, top-right.
fn fence_actions() -> gpui::Div {
    div()
        .absolute()
        .top(px(3.0))
        .right(px(5.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
}

/// The Copy chip itself, unpositioned.
fn copy_chip(code: &str, ctx: BlockCtx) -> Option<gpui::Stateful<gpui::Div>> {
    let BlockCtx {
        ix, opts, theme, ..
    } = ctx;
    let chrome_color = theme.code_block_text.unwrap_or(theme.text_muted);
    opts.copy.clone().map(|copy| {
        let copied = copy.copied_ix == Some(ix);
        let code_text: SharedString = code.to_string().into();
        let handler = copy.handler.clone();
        let fade_key = format!("{}-copy{ix}", opts.row_key);
        div()
            .id(SharedString::from(fade_key.clone()))
            .h(px(20.0))
            .px(px(6.0))
            .rounded(px(5.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .cursor_pointer()
            // Ghost-button hover wash fades over transition-colors like every
            // other interactive chrome (crate::kit::motion hover fades).
            .bg(crate::kit::motion::hover_blend(
                &fade_key,
                gpui::transparent_black(),
                theme.ink(0.08),
            ))
            .on_hover(crate::kit::motion::hover_listener(fade_key))
            .text_size(px(10.5))
            .text_color(chrome_color)
            .on_click(move |_, window, cx| handler(ix, code_text.clone(), window, cx))
            .child(
                crate::kit::icons::icon(if copied {
                    crate::kit::icons::CHECK
                } else {
                    crate::kit::icons::COPY
                })
                .size(px(12.0))
                .text_color(chrome_color),
            )
            .when(copied, |el| el.child(SharedString::from("Copied")))
    })
}

/// Paint color for a token class — the soft syntax palette (the
/// original's mdTheme code blocks are monochrome `#e7e7e7`, but the user
/// asked for color; these are the diff pane's hues, now shared by both).
pub fn token_color(kind: HighlightKind, theme: &Theme) -> Hsla {
    theme.syntax.color(kind)
}

/// Build the exact-cover `TextRun` list for one code line from its tokens.
/// Same font everywhere — recoloring can never change layout.
/// Build paint-only runs from the neutral Tree-sitter contract.
pub fn runs_for_syntax_line(
    line: &str,
    spans: &[HighlightSpan],
    mono: &gpui::Font,
    theme: &Theme,
) -> Vec<TextRun> {
    runs_for_syntax_line_with_plain(line, spans, mono, theme.text, theme)
}

pub fn runs_for_syntax_line_with_plain(
    line: &str,
    spans: &[HighlightSpan],
    mono: &gpui::Font,
    plain_color: Hsla,
    theme: &Theme,
) -> Vec<TextRun> {
    let plain = |len: usize| TextRun {
        len,
        font: mono.clone(),
        color: plain_color,
        background_color: None,
        underline: None,
        strikethrough: None,
        font_size: None,
    };
    // The runs must cover `line` exactly on char boundaries — gpui's text
    // layout `split_at`s by run length and panics otherwise. Spans can be
    // stale (the editor paints the previous parse until the re-highlight
    // lands), so clamp them to the line and snap them to boundaries.
    let floor = |mut ix: usize| {
        ix = ix.min(line.len());
        while !line.is_char_boundary(ix) {
            ix -= 1;
        }
        ix
    };
    let mut runs = Vec::new();
    let mut at = 0usize;
    for span in spans {
        let start = floor(span.range.start).max(at);
        let end = floor(span.range.end);
        if end <= start {
            continue;
        }
        if start > at {
            runs.push(plain(start - at));
        }
        let mut run = plain(end - start);
        run.color = token_color(span.kind, theme);
        runs.push(run);
        at = end;
    }
    if at < line.len() {
        runs.push(plain(line.len() - at));
    }
    runs.retain(|run| run.len > 0);
    runs
}

#[cfg(test)]
mod tests;
