//! The mark that ends a turn the owner stopped (round 6 N5): on every
//! runtime a Stop ends the run `Done{interrupted}`, which the engine writes
//! as the segment's `aborted` status. Such a segment closes with a quiet
//! "Stopped" rule on both clients. An `aborted` segment that carries an
//! error part (an engine restart's "Run interrupted…" note, a refused
//! start) already says why it ended, so it gets no mark. Shared through
//! protocol/vectors/turn-end-marks-v1.json.

/// The words of the mark.
pub const STOPPED_MARK: &str = "Stopped";

/// The mark under an assistant segment: `status` is the doc's message
/// status (`streaming`, `complete`, `aborted`), `has_error` whether the
/// segment carries an error part.
pub fn turn_end_mark(status: Option<&str>, has_error: bool) -> Option<&'static str> {
    (status == Some("aborted") && !has_error).then_some(STOPPED_MARK)
}
