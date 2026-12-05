//! The stub an encrypted chat's `chat2/{chatId}` room holds
//! (docs/design/e2e-chats.md §5.2): a plaintext session doc with one complete
//! assistant message, the placeholder shipped clients show instead of the
//! chat. Built the same on every host: a fixed Loro peer id and the chat's
//! creation time, so posting it again changes nothing.

use loro::LoroDoc;

use crate::{DocError, MessagePart, MessageRole, MessageStatus, SessionDoc, SessionMessageEntry};

/// The stub's Loro peer id (no real device ever gets it: device peers are
/// random 64-bit ids, this one spells "e2e stub").
pub const STUB_PEER: u64 = 0x0e2e_5745_0000_0001;
/// The stub message's entry id.
pub const STUB_MESSAGE_ID: &str = "e2e-stub";
/// What the stub says (O1 placeholder wording, §15 Q1).
pub const STUB_TEXT: &str = cypher_e2e::fields::CHAT_PREVIEW;

/// The stub for `chat_id` created at `created_at` (epoch ms): its snapshot
/// and its version vector (the frontier a new encrypted chat's stub
/// advertises).
pub fn e2e_stub(chat_id: &str, created_at: i64) -> Result<(Vec<u8>, Vec<u8>), DocError> {
    let doc = LoroDoc::new();
    doc.set_peer_id(STUB_PEER)
        .map_err(|e| DocError::Schema(format!("stub peer: {e}")))?;
    let meta = doc.get_map("meta");
    meta.insert("chatId", chat_id)?;
    meta.insert("schemaVersion", crate::SESSION_SCHEMA_VERSION as i64)?;
    meta.insert("epoch", 2_i64)?;
    doc.commit();
    let session = SessionDoc::from_doc(doc);
    session.push_message(&SessionMessageEntry {
        id: STUB_MESSAGE_ID.to_string(),
        role: MessageRole::Assistant,
        parts: vec![MessagePart::Text {
            id: "p0".into(),
            text: STUB_TEXT.to_string(),
            agent_text: None,
        }],
        created_at,
        device_id: String::new(),
        status: Some(MessageStatus::Complete),
        continuation_of: None,
        completed_at: Some(created_at),
        comments: Vec::new(),
        models: Vec::new(),
        turn_changes: None,
        recovery: None,
    })?;
    let doc = session.doc();
    let snapshot = doc
        .export(loro::ExportMode::Snapshot)
        .map_err(|e| DocError::Schema(format!("stub export: {e}")))?;
    Ok((snapshot, doc.oplog_vv().encode()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_is_one_complete_assistant_message_and_is_deterministic() {
        let (a, vv_a) = e2e_stub("c1", 1_000).unwrap();
        let (b, vv_b) = e2e_stub("c1", 1_000).unwrap();
        assert_eq!(vv_a, vv_b);
        let doc = LoroDoc::new();
        doc.import(&a).unwrap();
        doc.import(&b).unwrap();
        let session = SessionDoc::from_doc(doc);
        let entries = session.read_entries().unwrap();
        assert_eq!(entries.len(), 1, "posting it twice adds nothing");
        let json = serde_json::to_string(&entries).unwrap();
        assert!(json.contains(STUB_TEXT), "{json}");
    }
}
