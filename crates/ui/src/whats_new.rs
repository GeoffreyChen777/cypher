//! The one-time "What's new" card after a large update: a few slides, each a
//! picture over a title and a line of copy. The shell renders it
//! (`shell/whats_new.rs`); this module holds what it says.
//!
//! - Show it again after a later update: rewrite [`SLIDES`] and bump
//!   [`UPDATE_INTRO_VERSION`]. A `ui-settings.json` that recorded a lower
//!   number (`seenUpdateIntro`) shows the card once; new installs skip it.
//! - Add a screenshot: put the file in `crates/ui/assets/whats-new/` and set
//!   the slide's `image` to `Some(include_bytes!("../assets/whats-new/…"))`.
//!   PNG, JPEG or WebP at 1040×650 (the picture's 520×325 at 2x). Each file
//!   ships inside the binary: a palette PNG of 32 colours keeps a window
//!   shot near 40 KB. A slide without one shows its icon instead.
//! - Preview: `CYPHER_OPEN_DIALOG=whats-new` opens it on every launch.

use gpui::SharedString;

use crate::kit::icons;

/// The card's edition. Bump it with new [`SLIDES`] to show the card again.
pub const UPDATE_INTRO_VERSION: u32 = 2;

/// The asset path prefix [`asset`] serves (through `kit::icons::Assets`).
const ASSET_PREFIX: &str = "whats-new/";

pub struct Slide {
    pub title: &'static str,
    pub body: &'static str,
    /// Shown in place of the picture while [`Self::image`] is `None`.
    pub icon: &'static str,
    /// An embedded screenshot (`include_bytes!`).
    pub image: Option<&'static [u8]>,
}

pub const SLIDES: &[Slide] = &[
    Slide {
        title: "Parallel topics",
        body: "Keep several topics open at once in one workspace. Each tracks its own draft, \
               work and reminders — open another beside it or start a new one while the agent is busy.",
        icon: icons::CHAT_ROUND_LINE,
        image: Some(include_bytes!("../assets/whats-new/parallel-topics.png")),
    },
    Slide {
        title: "Delegate & steer work",
        body: "Scoped single-project tasks launch straight into an isolated worktree without a \
               separate approval card, while larger plans still ask first. Steer running work live.",
        icon: icons::GIT_WORKTREE,
        image: Some(include_bytes!("../assets/whats-new/delegate-steer.png")),
    },
    Slide {
        title: "Topic-anchored history",
        body: "History, Decisions, Activity, Connections and Memory live in one sheet at the top \
               of the sidebar. History groups each topic with the work it ran, plus All Work.",
        icon: icons::BOOK,
        image: Some(include_bytes!("../assets/whats-new/topic-history.png")),
    },
    Slide {
        title: "Clearer notifications",
        body: "Chimes and alerts now tell apart approvals, questions, failures, completions, \
               plans and reminders — routing to the right topic, with standing routines quiet by default.",
        icon: icons::BELL,
        image: Some(include_bytes!("../assets/whats-new/notifications.png")),
    },
    Slide {
        title: "Cleaner transcripts",
        body: "Long tool runs fold into a compact summary pill, and expanded history rows drop \
               their outer borders so replies stay easy to scan while every step stays a click away.",
        icon: icons::DOCUMENT,
        image: Some(include_bytes!("../assets/whats-new/transcript-history.png")),
    },
];

/// Whether the card opens at boot: an edition this user has not seen, unless
/// first-run setup is still ahead (a new install has nothing to compare).
pub fn should_show(seen: u32, setup_completed: bool, debug: bool) -> bool {
    debug || (setup_completed && seen < UPDATE_INTRO_VERSION)
}

/// The `img()` path of slide `index`'s screenshot, when it has one.
pub fn image_path(index: usize) -> Option<SharedString> {
    SLIDES.get(index)?.image?;
    Some(format!("{ASSET_PREFIX}{index}").into())
}

/// The bytes behind an [`image_path`].
pub fn asset(path: &str) -> Option<&'static [u8]> {
    let index = path.strip_prefix(ASSET_PREFIX)?.parse::<usize>().ok()?;
    SLIDES.get(index)?.image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_once_per_edition_and_never_before_setup() {
        assert!(should_show(0, true, false));
        assert!(should_show(UPDATE_INTRO_VERSION - 1, true, false));
        assert!(!should_show(UPDATE_INTRO_VERSION, true, false));
        assert!(!should_show(0, false, false));
        assert!(should_show(UPDATE_INTRO_VERSION, true, true));
    }

    #[test]
    fn image_paths_resolve_only_for_slides_with_images() {
        for (index, slide) in SLIDES.iter().enumerate() {
            let path = image_path(index);
            assert_eq!(path.is_some(), slide.image.is_some());
            if let Some(path) = path {
                let bytes = asset(&path).expect("slide image bytes");
                assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
            }
        }
        assert!(asset("whats-new/99").is_none());
        assert!(asset("icons/bot.svg").is_none());
    }
}
