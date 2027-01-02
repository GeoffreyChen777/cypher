//! Embedded icon assets + the gpui [`AssetSource`] that serves them.
//!
//! The set mirrors the original zeron's icon usage exactly:
//! - Most glyphs come from the **Solar Icons** set (Linear weight) by 480 Design,
//!   the same set the Electron app used via `@solar-icons/react`. Solar Icons is
//!   licensed under CC BY 4.0 (https://creativecommons.org/licenses/by/4.0/);
//!   attribution: "Solar Icons by 480 Design".
//! - The terminal tab glyphs (`terminal`, `plus`, `close`) are ports of the
//!   hand-drawn inline SVGs in zeron's `terminal-panel.tsx`.
//! - The harness brand marks (`claude-mark`, `openai-mark`) are
//!   ports of zeron's `icons.tsx`. gpui tints SVGs with the text color, so the
//!   Claude mark's brand orange is applied at the call site ([`claude_brand`]).
//! - `github-mark` is the `mark-github` glyph from GitHub's Octicons (MIT).
//!
//! Icons render via [`icon`]: `icon(icons::PAPERCLIP).size(px(16.)).text_color(…)`.

use std::borrow::Cow;

use gpui::{
    AssetSource, Hsla, ObjectFit, Result, SharedString, Styled as _, StyledImage as _, Svg, img,
    svg,
};

macro_rules! icon_assets {
    ($(($const_name:ident, $path:literal)),+ $(,)?) => {
        $(pub const $const_name: &str = concat!("icons/", $path, ".svg");)+

        /// A registered glyph by its SVG's base name (`"command"` →
        /// `icons/command.svg`), for names that come from data (the tool
        /// catalogue's `desktop` column).
        pub fn by_name(name: &str) -> Option<&'static str> {
            match name {
                $($path => Some($const_name),)+
                _ => None,
            }
        }

        /// The official Cypher app icon — raster brand artwork (served from the
        /// master `packaging/cypher.png`), not a glyph.
        pub const CYPHER_APP_ICON: &str = "images/cypher-app-icon.png";

        /// Serves the embedded glyph icons (SVG) and the app icon (PNG) to
        /// gpui's renderers.
        pub struct Assets;

        impl AssetSource for Assets {
            fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
                if let Some(bytes) = crate::whats_new::asset(path) {
                    return Ok(Some(Cow::Borrowed(bytes)));
                }
                Ok(match path {
                    $(concat!("icons/", $path, ".svg") => Some(Cow::Borrowed(
                        include_bytes!(concat!("../../assets/icons/", $path, ".svg")).as_slice(),
                    )),)+
                    CYPHER_APP_ICON => Some(Cow::Borrowed(
                        include_bytes!("../../../../packaging/cypher.png").as_slice(),
                    )),
                    _ => None,
                })
            }

            fn list(&self, path: &str) -> Result<Vec<SharedString>> {
                let all = [$(concat!("icons/", $path, ".svg")),+, CYPHER_APP_ICON];
                Ok(all
                    .iter()
                    .filter(|p| p.starts_with(path))
                    .map(|p| SharedString::from(*p))
                    .collect())
            }
        }
    };
}

icon_assets![
    // Solar Icons (Linear), CC BY 4.0 — 480 Design.
    (MONITOR, "monitor"),
    (LAPTOP, "laptop"),
    (FOLDER_WITH_FILES, "folder-with-files"),
    (FOLDER, "folder"),
    // Solar `add-folder` (Linear): the folder with a plus — the file tree's
    // New Folder.
    (FOLDER_ADD, "folder-add"),
    // Solar `gallery` (Linear) — image files in the file tree.
    (GALLERY, "gallery"),
    // Hand-drawn git-branch glyph in the Solar Linear style (like the
    // terminal/plus/return ports) — the set has no branch icon.
    (GIT_BRANCH, "git-branch"),
    // Linked worktree: a shared root branching into independent checkouts.
    (GIT_WORKTREE, "git-worktree"),
    // Compact history-ref glyphs, drawn in the same linear style.
    (CLOUD, "cloud"),
    // The same cloud, slashed (the stroke is masked open around the slash):
    // a project's host machine can't be reached.
    (CLOUD_OFF, "cloud-off"),
    (TAG, "tag"),
    // Solar `pin-linear` (the tilted pushpin), like the rest of the set.
    (PIN, "pin"),
    (SIDEBAR_MINIMALISTIC, "sidebar-minimalistic"),
    // Mirrored variant (zeron window-controls.tsx `-scale-x-100`): the LEFT
    // sidebar toggle shows the panel line on the left; gpui divs have no
    // scale transform at the pinned rev, so the flip is baked into the asset.
    (SIDEBAR_MINIMALISTIC_LEFT, "sidebar-minimalistic-left"),
    // "Open in New Window" — drawn in the Solar linear style (the same frame
    // as `sidebar-minimalistic`, with a title bar and two window dots).
    (WINDOW_FRAME, "window-frame"),
    (KEY_MINIMALISTIC, "key-minimalistic"),
    // A padlock drawn in the Solar Linear style (after its
    // `lock-keyhole-minimalistic`): an end-to-end encrypted chat.
    (LOCK, "lock"),
    // The same padlock with its shackle open (after Solar's
    // `lock-keyhole-minimalistic-unlocked`): a plaintext chat under an
    // encrypted default (`cypher_proto::EncryptionBadge::Plaintext`).
    (LOCK_OPEN, "lock-open"),
    // Solar `shield-check` (Linear) — Settings → Permissions.
    (SHIELD_CHECK, "shield-check"),
    // Permission states on a command's row, each the shield with its mark:
    // Solar `shield-keyhole-minimalistic` (held by the sandbox) and
    // `shield-cross` (refused), and `shield-out`, Solar's shield outline with
    // an arrow leaving it (ran outside the sandbox), drawn in the same stroke.
    (SHIELD_OUT, "shield-out"),
    (SHIELD_KEYHOLE, "shield-keyhole"),
    (SHIELD_CROSS, "shield-cross"),
    (KEYBOARD, "keyboard"),
    (ARROW_LEFT, "arrow-left"),
    (ARROW_RIGHT, "arrow-right"),
    (ARROW_UP, "arrow-up"),
    // arrow-up mirrored (like the sidebar flip) — the Solar Linear set here
    // has no plain arrow-down.
    (ARROW_DOWN, "arrow-down"),
    // Hand-drawn return/enter arrow in the Solar Linear style (like the
    // terminal/plus/close ports) — the set has no return glyph.
    (RETURN, "return"),
    // Hand-drawn turn-down-right arrow in the Solar Linear style — the
    // desktop port of iOS's `arrow.turn.down.right` steer label.
    (STEER, "steer"),
    (ALT_ARROW_DOWN, "alt-arrow-down"),
    // Hand-drawn expand/maximize arrows in the Solar Linear style (like the
    // terminal/plus/return ports) — the set has no expand glyph.
    (EXPAND_ARROWS, "expand-arrows"),
    // Hand-drawn fold-all chevrons, drawn as a family with EXPAND_ARROWS
    // (same stroke, caps, 90° joints) — Solar has no unfold-less either.
    (FOLD_VERTICAL, "fold-vertical"),
    // Hand-drawn layout indicators in the same linear stroke family.
    (DIFF_UNIFIED, "diff-unified"),
    (DIFF_SPLIT, "diff-split"),
    (ALT_ARROW_LEFT, "alt-arrow-left"),
    (ALT_ARROW_RIGHT, "alt-arrow-right"),
    // Hand-drawn up/down chevron pair in the Solar Linear style: the
    // sidebar logo's mode switch.
    (ALT_ARROW_UP_DOWN, "alt-arrow-up-down"),
    (SMARTPHONE, "smartphone"),
    (ARCHIVE_UP_MINIMALISTIC, "archive-up-minimalistic"),
    (REFRESH, "refresh"),
    (RESTART, "restart"),
    (TUNING, "tuning"),
    (PAPERCLIP, "paperclip"),
    (PEN, "pen"),
    (ARCHIVE_MINIMALISTIC, "archive-minimalistic"),
    (TRASH_BIN_MINIMALISTIC, "trash-bin-minimalistic"),
    (SETTINGS_MINIMALISTIC, "settings-minimalistic"),
    (LOGOUT_2, "logout-2"),
    (MAGNIFER, "magnifer"),
    (COMMAND, "command"),
    (DOCUMENT, "document"),
    (DOCUMENT_ADD, "document-add"),
    (GLOBAL, "global"),
    (CHECKLIST, "checklist"),
    (WIDGET, "widget"),
    // Hand-drawn `</>` in the Solar Linear style — the script chip (Pi
    // codemode); the embedded set has no code glyph.
    (CODE, "code"),
    // Solar `lightbulb-minimalistic` (Linear) — a thought in a work timeline.
    (LIGHTBULB, "lightbulb-minimalistic"),
    // Hand-drawn in the Solar Linear style for the `/` menu's commands (the
    // embedded set has none of these): Fast mode, a goal, delegating to
    // subagents, the subagents themselves, live activity, a skill.
    (BOLT, "bolt"),
    (FLAG, "flag"),
    (HIERARCHY, "hierarchy"),
    (USERS, "users"),
    (PULSE, "pulse"),
    (BOOK, "book"),
    // The Botboard's Schedule and Network: a clock for routines and tasks
    // (Run now uses PLAY below), and two linked rings for a connection.
    (CLOCK, "clock-circle"),
    (HOURGLASS, "hourglass"),
    (LINK, "link"),
    (WIFI_OFF, "wifi-off"),
    (CLOSE_CIRCLE, "close-circle"),
    // Hand-drawn info glyph in the Solar Linear style (like the terminal/
    // plus/return ports) — the embedded set has no info-circle.
    (INFO_CIRCLE, "info-circle"),
    // Drawn as a family with INFO_CIRCLE (same circle, same round-capped
    // dot) — the set has no question-circle either. Marks a session parked on
    // the user's answer in the sessions sidebar.
    (QUESTION_CIRCLE, "question-circle"),
    (DANGER_TRIANGLE, "danger-triangle"),
    (CHAT_ROUND_LINE, "chat-round-line"),
    (ISSUE, "issue"),
    // Hand-drawn pull request glyph, drawn as a family with GIT_BRANCH (same
    // circles and stroke) — the set has no pull request icon.
    (PULL_REQUEST, "pull-request"),
    (GITHUB_MARK, "github-mark"),
    // Hand-drawn bell + speaker in the Solar Linear style (like the terminal/
    // plus/return ports) — the embedded set has neither.
    (BELL, "bell"),
    (VOLUME_LOUD, "volume-loud"),
    // Hand-drawn cypher glyphs (terminal-panel.tsx / composer-actions.tsx /
    // menu-check.tsx / logo.tsx).
    (TERMINAL, "terminal"),
    (PLUS, "plus"),
    (CLOSE, "close"),
    (CHECK, "check"),
    // Tool-chip status pair drawn to `check`'s weight: a cross for a failed
    // call, and a ring with a quarter arc the chip rotates while it runs.
    (CROSS, "cross"),
    (SPINNER, "spinner"),
    (COPY, "copy"),
    // Hand-drawn star pair in the Solar Linear style (like the terminal/
    // plus/return ports) — outline for the favorite affordance, bold for the
    // favorited state and the picker's favorites rail tab.
    (STAR, "star"),
    (STAR_BOLD, "star-bold"),
    // Agent bot faces, hand-drawn in the Solar Linear style for bot avatars.
    (BOT, "bot"),
    (BOT_ROUND, "bot-round"),
    (BOT_VISOR, "bot-visor"),
    (BOT_SQUARE, "bot-square"),
    (BOT_HAPPY, "bot-happy"),
    (BOT_CYCLOPS, "bot-cyclops"),
    (BOT_CAT, "bot-cat"),
    (BOT_GHOST, "bot-ghost"),
    (BOT_CHIP, "bot-chip"),
    (BOT_HELMET, "bot-helmet"),
    (BOT_TV, "bot-tv"),
    (BOT_SLEEPY, "bot-sleepy"),
    (BOT_HEADSET, "bot-headset"),
    // Avatar symbols for what a workspace is about (Solar Linear).
    (CASE_MINIMALISTIC, "case-minimalistic"),
    (GRAPH_UP, "graph-up"),
    (DOLLAR_MINIMALISTIC, "dollar-minimalistic"),
    (CART_LARGE_MINIMALISTIC, "cart-large-minimalistic"),
    (BUILDINGS, "buildings-2"),
    (CALENDAR, "calendar"),
    (LETTER, "letter"),
    (USERS_GROUP_ROUNDED, "users-group-rounded"),
    (SERVER, "server"),
    (DATABASE, "database"),
    (BUG, "bug"),
    (ROCKET, "rocket-2"),
    (MAGIC_STICK, "magic-stick-3"),
    (PALETTE, "palette"),
    (CAMERA, "camera"),
    (MUSIC_NOTE, "music-note-2"),
    (ACADEMIC_CAP, "square-academic-cap"),
    (TEST_TUBE, "test-tube"),
    (HOME_SMILE, "home-smile"),
    (HEART, "heart"),
    (LEAF, "leaf"),
    (FIRE, "fire"),
    (CUP_HOT, "cup-hot"),
    (GAMEPAD, "gamepad"),
    (MAP_POINT, "map-point"),
    (TARGET, "target"),
    (PLANET, "planet"),
    (PLANE, "plain-2"),
    (SUN, "sun-2"),
    (HEALTH, "health"),
    // A bot's pause switch and a routine's Run now, hand-drawn in the Solar
    // Linear style.
    (PAUSE, "pause"),
    (PLAY, "play"),
    // Harness brand marks (icons.tsx).
    (CLAUDE_MARK, "claude-mark"),
    (OPENAI_MARK, "openai-mark"),
    (PI_MARK, "pi-mark"),
    // Antigravity: a plain hand-drawn glyph (a rising apex and a dot), not
    // Google's artwork; monochrome like Pi's.
    (ANTIGRAVITY_MARK, "antigravity-mark"),
];

/// The Claude mark's brand orange (`#D97757`) — cypher keeps it even on the
/// monochrome surface.
pub fn claude_brand() -> Hsla {
    gpui::rgb(0xD97757).into()
}

/// An icon element for an embedded asset path. Size and colour are set by the
/// caller (`.size(..)`, `.text_color(..)`), matching the web app's
/// `[&_svg]:size-4` idiom.
pub fn icon(path: &'static str) -> Svg {
    svg().path(path).flex_none()
}

/// The official Cypher app icon as a raster image element — unlike the glyph
/// SVGs it is never tinted (it is brand artwork, not a monochrome glyph).
/// Square size is set by the caller (`.size(..)` / `.w(..).h(..)`);
/// [`ObjectFit::Contain`] keeps the square artwork unclipped at any ratio.
pub fn cypher_app_icon() -> gpui::Img {
    img(CYPHER_APP_ICON)
        .object_fit(ObjectFit::Contain)
        .flex_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_registered_icon_loads_and_parses() {
        let assets = Assets;
        for path in assets.list("icons/").unwrap() {
            let bytes = assets
                .load(&path)
                .unwrap()
                .unwrap_or_else(|| panic!("missing asset {path}"));
            let text = std::str::from_utf8(&bytes).expect("icon svg is utf-8");
            assert!(text.contains("<svg"), "{path} is not an svg");
            assert!(text.contains("viewBox"), "{path} lacks a viewBox");
        }
    }

    #[test]
    fn unknown_paths_are_none() {
        assert!(Assets.load("icons/nope.svg").unwrap().is_none());
    }

    #[test]
    fn list_filters_by_prefix() {
        assert!(!Assets.list("icons/").unwrap().is_empty());
        assert!(Assets.list("fonts/").unwrap().is_empty());
    }

    #[test]
    fn app_icon_is_an_embedded_png() {
        let bytes = Assets
            .load(CYPHER_APP_ICON)
            .unwrap()
            .expect("app icon loads");
        // PNG signature: 89 50 4E 47 0D 0A 1A 0A.
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn app_icon_is_listed() {
        let listed = Assets.list("images/").unwrap();
        assert!(listed.contains(&SharedString::from(CYPHER_APP_ICON)));
        assert!(
            !Assets
                .list("icons/")
                .unwrap()
                .contains(&SharedString::from(CYPHER_APP_ICON))
        );
    }
}
