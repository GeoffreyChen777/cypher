//! Image blocks in chat replies ([`Block::Image`]): the preview, the
//! column's full width ([`super::preview_size`]: a tall one cropped to 4:5,
//! its top kept, rounded with a hairline edge: [`picture_frame`]) with its
//! alt text as a caption, and the store of loaded images.
//!
//! The store follows the diagram store ([`super::mermaid`]): a surface asks
//! for every image a block shows before rendering it ([`request`]), with the
//! load to run when nobody has started it, and hears when it lands (the row
//! is then taller: it remeasures). Rendering only looks up ([`lookup`]).
//! Keys are scoped by chat: a relative path means another file elsewhere.
//! Bytes are decoded by gpui's image cache, once per loaded image.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, EntityId, Image, SharedString, Task, Window, div, img, prelude::*, px,
};

use super::image_source;
use super::parser::Block;
use super::render::BlockCtx;
use crate::kit::icons::{self, icon};
use crate::kit::theme::{hairline, ink, wash};

/// The neutral box an image holds while it loads.
pub const PLACEHOLDER_HEIGHT: f32 = 120.0;
const RADIUS: f32 = 8.0;
/// Loaded images kept; older ones load again when shown.
const MAX_READY: usize = 64;
/// A failed load is tried again when asked for after this long (the file
/// may exist by now).
const RETRY_AFTER: Duration = Duration::from_secs(20);

/// One image of one chat.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub scope: SharedString,
    pub src: SharedString,
}

/// Where the viewer can take a loaded image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A file of the chat, as its link handler opens it.
    File(String),
    Url(String),
    /// Carried in the reply itself.
    Inline,
}

/// A loaded image: its bytes (gpui decodes them once) and natural size.
#[derive(Clone)]
pub struct Loaded {
    pub image: Arc<Image>,
    pub width: f32,
    pub height: f32,
    pub origin: Origin,
    /// The widest (points) it stays sharp at: an SVG is rasterized for the
    /// column it was loaded for and loads again for a wider one; a bitmap
    /// is as sharp as it gets (`f32::INFINITY`).
    pub sharp_to: f32,
}

/// State of an inline session-scoped read-only folder grant on an outside card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrantStatus {
    /// Ready to ask the host to allow this folder.
    Idle,
    /// `GrantChatReadRoot` is currently in flight for this folder.
    Granting,
    /// The host refused the grant (sensitive/broad root or host error).
    Refused(SharedString),
}

/// Metadata for a file outside the chat's readable roots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutsideInfo {
    /// Normalized outside file path.
    pub path: String,
    /// Containing folder path to send to `GrantChatReadRoot` (`None` when not
    /// grantable, e.g. relative path without a chat folder).
    pub folder: Option<String>,
    /// Readable full folder path for card context (e.g. `/tmp`, `~/Desktop`).
    pub folder_context: Option<SharedString>,
    /// Concise button label (`Allow /tmp`, `Allow ~/Desktop`, `Allow …/shots`).
    pub allow_label: Option<SharedString>,
    /// Current grant status.
    pub status: GrantStatus,
}

impl OutsideInfo {
    /// Build outside metadata from a normalized outside file path and the
    /// chat host's optional home directory. When `can_grant` is `false` (for
    /// example, a chat with no `cwd`), no `Allow` action is offered.
    pub fn from_path(path: String, home: Option<&str>, can_grant: bool) -> Self {
        let folder = can_grant
            .then(|| image_source::outside_folder(&path))
            .flatten();
        let folder_context = folder
            .as_deref()
            .map(|f| SharedString::from(image_source::display_folder(f, home)));
        let allow_label = folder
            .as_deref()
            .map(|f| SharedString::from(image_source::allow_folder_label(f, home)));
        Self {
            path,
            folder,
            folder_context,
            allow_label,
            status: GrantStatus::Idle,
        }
    }
}

/// Why a chat image or file preview failed to load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// `ListChatFileRoots` is still in flight; keep rendering the neutral
    /// pending placeholder and re-request once the list arrives.
    WaitingForRoots,
    /// The file lies outside every readable root for this chat.
    Outside(OutsideInfo),
    /// Any other load failure (missing, too large, network, unsupported).
    Failed(SharedString),
}

impl From<SharedString> for LoadError {
    fn from(reason: SharedString) -> Self {
        Self::Failed(reason)
    }
}

impl From<&'static str> for LoadError {
    fn from(reason: &'static str) -> Self {
        Self::Failed(reason.into())
    }
}

/// Outcome of calling `begin_grant` on an outside-card store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantTransition {
    /// At least one matching outside entry moved into `Granting`.
    Started,
    /// A grant for this `(scope, folder)` was already in flight.
    AlreadyGranting,
    /// No outside entries matched this `(scope, folder)`.
    None,
}

/// What [`lookup`] finds.
#[derive(Clone)]
pub enum Shown {
    Pending,
    Ready(Loaded),
    Outside(OutsideInfo),
    Failed(SharedString),
}

type Waiter = Box<dyn FnOnce(&mut App)>;

enum State {
    Pending(Vec<(EntityId, Waiter)>),
    /// Waiting for an in-flight `ListChatFileRoots` reply before settling
    /// whether this path is outside or covered by a persisted grant.
    WaitingForRoots,
    Ready(Loaded),
    /// Shown as it is while it loads again for a wider column.
    Sharpening(Loaded, Vec<(EntityId, Waiter)>),
    Outside(OutsideInfo),
    Failed(SharedString, Instant),
}

struct Entry {
    state: State,
    used: u64,
}

#[derive(Default)]
struct Store {
    entries: HashMap<Key, Entry>,
    clock: u64,
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::default());
}

/// What `key` shows now.
pub fn lookup(key: &Key) -> Shown {
    if let Some(handle) = key.src.strip_prefix("desktop-screenshot:")
        && !cypher_engine::computer_use::preview::is_live(handle)
    {
        STORE.with(|s| s.borrow_mut().entries.remove(key));
        return Shown::Failed("Local screenshot preview unavailable".into());
    }
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        store.clock += 1;
        let now = store.clock;
        match store.entries.get_mut(key) {
            Some(entry) => {
                entry.used = now;
                match &entry.state {
                    State::Pending(_) | State::WaitingForRoots => Shown::Pending,
                    State::Ready(loaded) | State::Sharpening(loaded, _) => {
                        Shown::Ready(loaded.clone())
                    }
                    State::Outside(info) => Shown::Outside(info.clone()),
                    State::Failed(reason, _) => Shown::Failed(reason.clone()),
                }
            }
            None => Shown::Pending,
        }
    })
}

/// Load `key` with `load` unless it is loaded, loading, or failed only
/// moments ago; one loaded for a narrower column than `width` (points,
/// see [`Loaded::sharp_to`]) loads again, showing meanwhile. `on_ready`
/// runs on the asking entity when it lands — once per entity, however often
/// it asks meanwhile.
pub fn request<T: 'static>(
    key: Key,
    width: f32,
    cx: &mut Context<T>,
    load: impl FnOnce(&mut Context<T>) -> Task<Result<Loaded, LoadError>>,
    on_ready: impl FnOnce(&mut T, &mut Context<T>) + 'static,
) {
    let entity = cx.entity_id();
    let weak = cx.weak_entity();
    let waiter: Waiter = Box::new(move |cx: &mut App| {
        weak.update(cx, |this, cx| on_ready(this, cx)).ok();
    });
    let start = STORE.with(|store| {
        let mut store = store.borrow_mut();
        store.clock += 1;
        let now = store.clock;
        match store.entries.get_mut(&key) {
            Some(entry) => {
                entry.used = now;
                match &mut entry.state {
                    State::Pending(waiters) | State::Sharpening(_, waiters) => {
                        if !waiters.iter().any(|(id, _)| *id == entity) {
                            waiters.push((entity, waiter));
                        }
                        false
                    }
                    State::Ready(loaded) if loaded.sharp_to < width => {
                        entry.state = State::Sharpening(loaded.clone(), vec![(entity, waiter)]);
                        true
                    }
                    State::Failed(_, at) if at.elapsed() > RETRY_AFTER => {
                        entry.state = State::Pending(vec![(entity, waiter)]);
                        true
                    }
                    _ => false,
                }
            }
            None => {
                store.entries.insert(
                    key.clone(),
                    Entry {
                        state: State::Pending(vec![(entity, waiter)]),
                        used: now,
                    },
                );
                true
            }
        }
    });
    if !start {
        return;
    }
    let task = load(cx);
    cx.spawn(async move |_, cx| {
        let loaded = task.await;
        cx.update(|cx| land(key, loaded, cx));
    })
    .detach();
}

fn land(key: Key, loaded: Result<Loaded, LoadError>, cx: &mut App) {
    let waiters = STORE.with(|store| {
        let mut store = store.borrow_mut();
        let waiters = match store.entries.get_mut(&key) {
            Some(entry) => {
                let state = match (loaded, &entry.state) {
                    (Ok(loaded), _) => State::Ready(loaded),
                    // A failed sharpening keeps what showed.
                    (Err(_), State::Sharpening(shown, _)) => State::Ready(shown.clone()),
                    (Err(LoadError::WaitingForRoots), _) => State::WaitingForRoots,
                    (Err(LoadError::Outside(info)), _) => State::Outside(info),
                    (Err(LoadError::Failed(reason)), _) => State::Failed(reason, Instant::now()),
                };
                match std::mem::replace(&mut entry.state, state) {
                    State::Pending(waiters) | State::Sharpening(_, waiters) => waiters,
                    _ => Vec::new(),
                }
            }
            None => Vec::new(),
        };
        let ready = store
            .entries
            .values()
            .filter(|entry| matches!(entry.state, State::Ready(_)))
            .count();
        if ready > MAX_READY {
            let mut ages: Vec<u64> = store
                .entries
                .values()
                .filter(|entry| matches!(entry.state, State::Ready(_)))
                .map(|entry| entry.used)
                .collect();
            ages.sort_unstable();
            let cutoff = ages[ready - MAX_READY - 1];
            store
                .entries
                .retain(|_, entry| !matches!(entry.state, State::Ready(_)) || entry.used > cutoff);
        }
        waiters
    });
    for (_, waiter) in waiters {
        waiter(cx);
    }
}

/// Mark every outside image entry for `(scope, folder)` as `Granting`.
/// Returns `AlreadyGranting` if any matching entry was already in flight.
pub fn begin_grant(scope: &str, folder: &str) -> GrantTransition {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        let mut already = false;
        let mut started = false;
        for (key, entry) in &mut store.entries {
            if key.scope.as_ref() != scope {
                continue;
            }
            if let State::Outside(info) = &mut entry.state
                && info
                    .folder
                    .as_deref()
                    .is_some_and(|f| image_source::same_folder(f, folder))
            {
                if info.status == GrantStatus::Granting {
                    already = true;
                } else {
                    info.status = GrantStatus::Granting;
                    started = true;
                }
            }
        }
        if already {
            GrantTransition::AlreadyGranting
        } else if started {
            GrantTransition::Started
        } else {
            GrantTransition::None
        }
    })
}

/// Record a host refusal/error on every outside image entry matching `(scope, folder)`.
pub fn fail_grant(scope: &str, folder: &str, message: SharedString) -> usize {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        let mut updated = 0;
        for (key, entry) in &mut store.entries {
            if key.scope.as_ref() != scope {
                continue;
            }
            if let State::Outside(info) = &mut entry.state
                && info
                    .folder
                    .as_deref()
                    .is_some_and(|f| image_source::same_folder(f, folder))
            {
                info.status = GrantStatus::Refused(message.clone());
                updated += 1;
            }
        }
        updated
    })
}

/// Evict waiting and outside image entries for `scope` so the active transcript
/// reloads them against updated roots. Keeps unrelated `Refused` entries unless
/// `include_refused` is `true`.
pub fn evict_outside(scope: &str, include_refused: bool) -> usize {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        let before = store.entries.len();
        store.entries.retain(|key, entry| {
            if key.scope.as_ref() != scope {
                return true;
            }
            match &entry.state {
                State::WaitingForRoots => false,
                State::Outside(info) => {
                    !include_refused && matches!(info.status, GrantStatus::Refused(_))
                }
                _ => true,
            }
        });
        before - store.entries.len()
    })
}

/// Every image `block` shows, nested ones included: `(src, alt)`.
pub fn sources(block: &Block) -> Vec<(&str, &str)> {
    fn walk<'a>(block: &'a Block, out: &mut Vec<(&'a str, &'a str)>) {
        match block {
            Block::Image { src, alt, .. } => out.push((src, alt)),
            Block::BlockQuote { children } => children.iter().for_each(|b| walk(b, out)),
            Block::List { items, .. } => items.iter().flatten().for_each(|b| walk(b, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(block, &mut out);
    out
}

/// A picture of natural size `width` × `height` filling the column by
/// [`super::preview_size`]: the frame is the column wide at the preview's
/// aspect, the picture inside it column wide at its own, its top at the
/// frame's top (a tall one is cut off at the frame's bottom). Style the
/// frame further (click, background, overlays).
pub fn picture_frame(image: Arc<Image>, width: f32, height: f32) -> gpui::Div {
    let size = super::preview_size::preview_size(1.0, width, height);
    div()
        .relative()
        .w_full()
        .aspect_ratio(size.aspect())
        .child(rounded_picture(
            image,
            size.cropped.then(|| size.content_aspect()),
        ))
}

/// `image` filling its box with [`RADIUS`] corners under a hairline edge:
/// a light picture (or a cropped one's cut) still shows where it ends.
/// `crop`: the picture's own aspect when it is taller than the box, drawn
/// box wide from the top and cut off at the bottom.
///
/// The picture rounds its own corners and the edge is drawn over it: gpui
/// clips overflow to a rectangle, so a frame's rounding never cuts its
/// child's square corners (they showed past the border).
pub fn rounded_picture(image: Arc<Image>, crop: Option<f32>) -> gpui::Div {
    let picture = match crop {
        // gpui's `img` only crops evenly (cover); painting the visible
        // part of the fitted box keeps the top and rounds the real corners.
        Some(aspect) => gpui::canvas(
            |_, _, _| {},
            move |bounds, (), window, cx| {
                let Some(data) = image.clone().use_render_image(window, cx) else {
                    return;
                };
                let fitted = gpui::Bounds {
                    origin: bounds.origin,
                    size: gpui::size(bounds.size.width, bounds.size.width / aspect.max(0.01)),
                };
                window
                    .paint_image_fitted(
                        bounds,
                        fitted,
                        gpui::Corners::all(px(RADIUS)),
                        data,
                        0,
                        false,
                    )
                    .ok();
            },
        )
        .size_full()
        .into_any_element(),
        None => img(image)
            .size_full()
            .rounded(px(RADIUS))
            .into_any_element(),
    };
    div().absolute().inset_0().child(picture).child(edge())
}

/// The hairline edge over a picture, at its [`RADIUS`].
pub fn edge() -> gpui::Div {
    div()
        .absolute()
        .inset_0()
        .rounded(px(RADIUS))
        .border_1()
        .border_color(hairline(0.11))
}

/// Opens the viewer for a clicked image.
pub type OpenHandler = Rc<dyn Fn(Key, SharedString, &mut Window, &mut App)>;

/// Requests a session-scoped read-only grant for an outside folder path.
pub type GrantHandler = Rc<dyn Fn(SharedString, &mut Window, &mut App)>;

/// What a surface does with images: the chat they load in, the viewer, and
/// optional inline granting for files outside the session's roots.
#[derive(Clone)]
pub struct ImageUi {
    pub scope: SharedString,
    pub on_open: OpenHandler,
    pub on_grant: Option<GrantHandler>,
}

/// Whether a grant error is a permanent host policy refusal (hide the retry
/// button) rather than a transient reachability or missing-folder error.
fn is_permanent_refusal(message: &str) -> bool {
    message.starts_with("Cannot grant access") || message.contains("needs an update")
}

/// Clean, neutral inline card for an image or file preview outside the chat's
/// readable roots. Shows concise folder context, a quiet neutral `Allow <folder>`
/// button (or `Allowing…` while in flight), and any inline host refusal message
/// with neutral status ink and no colored borders or glows.
pub(crate) fn outside_card(
    id: SharedString,
    glyph: &'static str,
    title: &str,
    info: &OutsideInfo,
    on_grant: Option<&GrantHandler>,
    theme: &crate::kit::theme::Theme,
) -> AnyElement {
    let subtitle: SharedString = match &info.folder_context {
        Some(folder) => format!("Outside this session · {folder}").into(),
        None => "Outside the session's folders".into(),
    };
    let refusal = match &info.status {
        GrantStatus::Refused(message) => Some(message.clone()),
        _ => None,
    };
    let action: Option<AnyElement> = match (
        info.folder.as_ref(),
        info.allow_label.as_ref(),
        on_grant,
        &info.status,
    ) {
        (Some(_), Some(_), Some(_), GrantStatus::Granting) => Some(
            div()
                .flex_none()
                .h(px(24.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .bg(ink(0.04))
                .flex()
                .items_center()
                .text_size(px(11.5))
                .text_color(theme.text_muted)
                .child("Allowing…")
                .into_any_element(),
        ),
        (Some(_), Some(_), Some(_), GrantStatus::Refused(msg)) if is_permanent_refusal(msg) => None,
        (Some(folder), Some(allow_label), Some(handler), _) => {
            let folder: SharedString = folder.clone().into();
            let handler = handler.clone();
            Some(
                div()
                    .id(SharedString::from(format!("{id}-allow")))
                    .flex_none()
                    .h(px(24.0))
                    .max_w(px(220.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .bg(wash(0.08))
                    .hover(|s| s.bg(wash(0.14)))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        handler(folder.clone(), window, cx);
                    })
                    .child(div().min_w_0().truncate().child(allow_label.clone()))
                    .into_any_element(),
            )
        }
        _ => None,
    };

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(RADIUS))
        .border_1()
        .border_color(hairline(0.11))
        .bg(ink(0.02))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    icon(glyph)
                        .size(px(14.0))
                        .flex_none()
                        .text_color(theme.text_muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.0))
                                .line_height(px(16.0))
                                .text_color(theme.text)
                                .child(SharedString::from(title.to_owned())),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.0))
                                .line_height(px(15.0))
                                .text_color(theme.text_muted)
                                .child(subtitle),
                        ),
                )
                .children(action),
        )
        .children(refusal.map(|message| {
            div()
                .pl(px(22.0))
                .text_size(px(11.5))
                .line_height(px(15.0))
                .text_color(theme.text_muted)
                .child(message)
        }))
        .into_any_element()
}

/// How an image without a caption is named in its error line.
pub fn label(src: &str, alt: &str) -> String {
    if !alt.trim().is_empty() {
        return alt.trim().to_owned();
    }
    if src.trim_start().to_ascii_lowercase().starts_with("data:") {
        return "Image".into();
    }
    let path = src.split(['?', '#']).next().unwrap_or(src);
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("Image")
        .to_owned()
}

/// An image block: the preview with its caption (when `caption`: the text
/// it stood in did not say its alt already), the neutral box while it loads,
/// or a line saying why it can't show.
pub fn render(src: &str, alt: &str, caption: bool, ctx: BlockCtx) -> AnyElement {
    let BlockCtx {
        ix, opts, theme, ..
    } = ctx;
    let caption = (caption && !alt.trim().is_empty()).then(|| {
        div()
            .text_size(px(12.0))
            .line_height(px(16.0))
            .text_color(theme.text_muted)
            .child(SharedString::from(alt.trim().to_owned()))
    });
    let Some(ui) = opts.images.clone() else {
        // A surface without images: the caption says what was there.
        return div().children(caption).into_any_element();
    };
    let key = Key {
        scope: ui.scope.clone(),
        src: SharedString::from(src.to_owned()),
    };
    let id = SharedString::from(format!("{}-image{ix}", opts.row_key));
    let body: AnyElement = match lookup(&key) {
        Shown::Pending => div()
            .w_full()
            .h(px(PLACEHOLDER_HEIGHT))
            .rounded(px(RADIUS))
            .bg(ink(0.035))
            .border_1()
            .border_color(hairline(0.08))
            .into_any_element(),
        Shown::Outside(info) => {
            return outside_card(
                id,
                icons::GALLERY,
                &label(src, alt),
                &info,
                ui.on_grant.as_ref(),
                theme,
            );
        }
        Shown::Failed(reason) => {
            return div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(RADIUS))
                .border_1()
                .border_color(hairline(0.11))
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(theme.text_muted)
                .child(
                    icon(icons::GALLERY)
                        .size(px(14.0))
                        .flex_none()
                        .text_color(theme.text_muted),
                )
                .child(div().min_w_0().child(SharedString::from(format!(
                    "{} — {reason}",
                    label(src, alt)
                ))))
                .into_any_element();
        }
        Shown::Ready(loaded) => {
            let on_open = ui.on_open.clone();
            let alt: SharedString = alt.trim().to_owned().into();
            picture_frame(loaded.image.clone(), loaded.width, loaded.height)
                .id(id)
                .cursor_pointer()
                .on_click(move |_, window, cx| on_open(key.clone(), alt.clone(), window, cx))
                .into_any_element()
        }
    };
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(body)
        .children(caption)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn a_wider_column_loads_again_showing_the_old_meanwhile(cx: &mut gpui::TestAppContext) {
        use std::cell::Cell;
        struct Host;
        let host = cx.new(|_| Host);
        let key = Key {
            scope: "sharpen-test".into(),
            src: "a.svg".into(),
        };
        let loads = Rc::new(Cell::new(0));
        let ask = |width: f32, result: Result<f32, &'static str>, cx: &mut gpui::TestAppContext| {
            let (key, loads) = (key.clone(), loads.clone());
            host.update(cx, |_, cx| {
                request(
                    key,
                    width,
                    cx,
                    move |_| {
                        loads.set(loads.get() + 1);
                        Task::ready(
                            result
                                .map(|sharp_to| Loaded {
                                    image: Arc::new(Image::from_bytes(
                                        gpui::ImageFormat::Svg,
                                        b"<svg/>".to_vec(),
                                    )),
                                    width: 10.0,
                                    height: 10.0,
                                    origin: Origin::Inline,
                                    sharp_to,
                                })
                                .map_err(LoadError::from),
                        )
                    },
                    |_, _| {},
                )
            });
        };
        let sharp_to = || match lookup(&key) {
            Shown::Ready(loaded) => Some(loaded.sharp_to),
            _ => None,
        };
        ask(512.0, Ok(512.0), cx);
        cx.run_until_parked();
        assert_eq!((loads.get(), sharp_to()), (1, Some(512.0)));
        // As wide or narrower: kept.
        ask(256.0, Ok(256.0), cx);
        ask(512.0, Ok(512.0), cx);
        cx.run_until_parked();
        assert_eq!(loads.get(), 1);
        // Wider: loads again, the old one showing until it lands.
        ask(768.0, Ok(768.0), cx);
        assert_eq!((loads.get(), sharp_to()), (2, Some(512.0)));
        cx.run_until_parked();
        assert_eq!(sharp_to(), Some(768.0));
        // A failed reload keeps what showed.
        ask(1024.0, Err("gone"), cx);
        cx.run_until_parked();
        assert_eq!((loads.get(), sharp_to()), (3, Some(768.0)));
    }

    #[test]
    fn errors_name_the_image() {
        assert_eq!(label("shots/a.png", " The chart "), "The chart");
        assert_eq!(label("shots/a.png", ""), "a.png");
        assert_eq!(label("https://x.dev/i/b.webp?s=2", ""), "b.webp");
        assert_eq!(label("data:image/png;base64,AAAA", ""), "Image");
    }

    #[test]
    fn blocks_list_their_images_nested_too() {
        let tree = super::super::parser::parse_full("- ![a](a.png)\n\n> ![b](b.gif)\n");
        let found: Vec<_> = tree.blocks.iter().flat_map(|b| sources(&b.block)).collect();
        assert_eq!(found, vec![("a.png", "a"), ("b.gif", "b")]);
    }

    #[gpui::test]
    fn outside_grant_transitions_and_eviction(cx: &mut gpui::TestAppContext) {
        struct Host;
        let host = cx.new(|_| Host);
        let scope: SharedString = "outside-img-test".into();
        let key_a = Key {
            scope: scope.clone(),
            src: "/tmp/a.png".into(),
        };
        let key_b = Key {
            scope: scope.clone(),
            src: "/private/tmp/b.png".into(),
        };
        let key_ssh = Key {
            scope: scope.clone(),
            src: "/Users/alice/.ssh/id.png".into(),
        };
        let key_wait = Key {
            scope: scope.clone(),
            src: "/tmp/waiting.png".into(),
        };

        let seed_outside = |key: Key, path: &'static str, cx: &mut gpui::TestAppContext| {
            host.update(cx, |_, cx| {
                request(
                    key,
                    256.0,
                    cx,
                    move |_| {
                        Task::ready(Err(LoadError::Outside(OutsideInfo::from_path(
                            path.into(),
                            Some("/Users/alice"),
                            true,
                        ))))
                    },
                    |_, _| {},
                )
            });
        };

        seed_outside(key_a.clone(), "/tmp/a.png", cx);
        seed_outside(key_b.clone(), "/private/tmp/b.png", cx);
        seed_outside(key_ssh.clone(), "/Users/alice/.ssh/id.png", cx);
        host.update(cx, |_, cx| {
            request(
                key_wait.clone(),
                256.0,
                cx,
                |_| Task::ready(Err(LoadError::WaitingForRoots)),
                |_, _| {},
            )
        });
        cx.run_until_parked();

        assert!(matches!(lookup(&key_wait), Shown::Pending));
        let Shown::Outside(info_a) = lookup(&key_a) else {
            panic!("expected outside for key_a");
        };
        assert_eq!(info_a.folder.as_deref(), Some("/tmp"));
        assert_eq!(info_a.allow_label.as_deref(), Some("Allow /tmp"));
        assert_eq!(info_a.status, GrantStatus::Idle);

        // Starting a grant transitions both /tmp and /private/tmp entries to
        // Granting, and a second click deduplicates with AlreadyGranting.
        assert_eq!(begin_grant(&scope, "/tmp"), GrantTransition::Started);
        assert_eq!(
            begin_grant(&scope, "/private/tmp"),
            GrantTransition::AlreadyGranting
        );
        assert!(matches!(
            lookup(&key_a),
            Shown::Outside(info) if info.status == GrantStatus::Granting
        ));
        assert!(matches!(
            lookup(&key_b),
            Shown::Outside(info) if info.status == GrantStatus::Granting
        ));

        // Refusal updates only the matching folder inline.
        assert_eq!(
            fail_grant(
                &scope,
                "/Users/alice/.ssh",
                "Cannot grant access to SSH keys.".into()
            ),
            1
        );
        assert!(matches!(
            lookup(&key_ssh),
            Shown::Outside(info)
                if info.status == GrantStatus::Refused("Cannot grant access to SSH keys.".into())
        ));

        // Evicting outside entries clears waiting + non-refused outside cards
        // while keeping unrelated refused cards intact.
        assert_eq!(evict_outside(&scope, false), 3);
        assert!(matches!(lookup(&key_a), Shown::Pending));
        assert!(matches!(lookup(&key_b), Shown::Pending));
        assert!(matches!(lookup(&key_wait), Shown::Pending));
        assert!(matches!(
            lookup(&key_ssh),
            Shown::Outside(info)
                if info.status == GrantStatus::Refused("Cannot grant access to SSH keys.".into())
        ));

        // Clean up thread-local store.
        assert_eq!(evict_outside(&scope, true), 1);
    }
}
