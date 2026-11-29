//! What the host does with a command that lands in a closed topic
//! (docs/design/workspace-segments.md §3.5), as a pure rule; the doc side
//! (`host/doc_host/topics.rs`) carries it out after the command's signature,
//! TTL and dedupe were checked as for any command.

use cypher_doc::SessionCommandKind;

/// The host's action for one command in a closed topic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardAction {
    /// A person's message: queue it in the current topic, mark this one
    /// applied ("Sent in the current topic").
    Forward,
    /// An agent's message: no agent writes to a closed topic.
    RejectClosed,
    /// A Stop: applied, nothing to stop.
    Nothing,
    /// An answer: a topic never closes with a question open.
    RejectSettled,
}

/// The rule: by the command's kind and whether an agent wrote it.
pub fn forward_action(kind: SessionCommandKind, authored: bool) -> ForwardAction {
    match kind {
        SessionCommandKind::Run | SessionCommandKind::Steer if authored => {
            ForwardAction::RejectClosed
        }
        SessionCommandKind::Run | SessionCommandKind::Steer => ForwardAction::Forward,
        SessionCommandKind::Interrupt => ForwardAction::Nothing,
        SessionCommandKind::RespondInput => ForwardAction::RejectSettled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_persons_message_moves() {
        use SessionCommandKind as K;
        assert_eq!(forward_action(K::Run, false), ForwardAction::Forward);
        assert_eq!(forward_action(K::Steer, false), ForwardAction::Forward);
        assert_eq!(forward_action(K::Run, true), ForwardAction::RejectClosed);
        assert_eq!(forward_action(K::Steer, true), ForwardAction::RejectClosed);
        for authored in [false, true] {
            assert_eq!(
                forward_action(K::Interrupt, authored),
                ForwardAction::Nothing
            );
            assert_eq!(
                forward_action(K::RespondInput, authored),
                ForwardAction::RejectSettled
            );
        }
    }
}
