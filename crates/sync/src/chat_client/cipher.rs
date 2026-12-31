//! The sealing hook of an encrypted chat's room (docs/design/e2e-chats.md
//! §4.4, §5): what the chat client calls on push, row, checkpoint and
//! frontier when it is joined to `e2e1/{chatId}` instead of `chat2/{chatId}`.
//!
//! Everything above it is unchanged: the outbox keeps plaintext Loro updates
//! (sealed only when the frame is built, so a batch can move between rooms),
//! the sink imports plaintext, and CRDT merges happen exactly as in a
//! plaintext chat. A row that doesn't open is skipped and the cursor
//! advances (as a malformed row always was); a checkpoint whose
//! `checkpointId` or frontier doesn't match the advertised frontier is a
//! torn pair, and the session dials again.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cypher_e2e::envelope::{self, CHECKPOINT_ID_LEN, ROOM};
use cypher_e2e::{Binding, ContentKey, Refusal};

/// Fixed AAD `batch_id` binding for `e2e1` `FRAME.stream` (0x0c) payloads
/// (W3-4). `FRAME.stream` carries `{ device }` without a per-batch id and uses
/// envelope kind `"row"` so Edge's header validator accepts it untouched;
/// Rust and Swift clients share this exact constant for domain separation from
/// UUID-keyed durable rows and cross-client interop.
pub const EPHEMERAL_STREAM_BATCH_ID: &str = "stream";

/// Where a chat's keys come from. The engine implements it over its key
/// ring and the chat's registry row.
///
/// Lock contract: the client may call these while holding its own state
/// lock, so an implementation must answer from its own cache and never take
/// an engine lock or touch a document. [`Self::refresh`] is the exception:
/// it is called with no client lock held.
pub trait ChatKeys: Send + Sync + 'static {
    /// The key new rows and checkpoints are sealed with (the newest of the
    /// row's keys); `None` while this device holds none.
    fn write_key(&self) -> Option<ContentKey>;
    /// Every key of the chat this device holds.
    fn read_keys(&self) -> Vec<ContentKey>;
    /// Look again (a key id the cache doesn't know arrived): re-read the
    /// registry row and the key ring. The default does nothing.
    fn refresh(&self) {}
}

/// Fixed keys (tests, and a chat whose keys never change while it is open).
pub struct StaticKeys(pub Vec<ContentKey>);

impl ChatKeys for StaticKeys {
    fn write_key(&self) -> Option<ContentKey> {
        self.0.last().cloned()
    }
    fn read_keys(&self) -> Vec<ContentKey> {
        self.0.clone()
    }
}

/// A decrypted frontier: the `checkpointId` it pairs with and the Loro
/// version vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFrontier {
    pub checkpoint_id: [u8; CHECKPOINT_ID_LEN],
    pub frontier: Vec<u8>,
}

/// A sealed checkpoint ready to post: the body and the `x-chat2-frontier`
/// header value (raw bytes; the caller base64-encodes it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedCheckpoint {
    pub body: Vec<u8>,
    pub frontier: Vec<u8>,
}

/// One encrypted chat's sealing hook.
pub struct RoomCipher {
    chat_id: String,
    keys: Arc<dyn ChatKeys>,
    /// Rows sealed through this cipher (the 2³⁰ re-key budget is counted by
    /// the host across sessions; this is the session's share).
    sealed: AtomicU64,
}

impl std::fmt::Debug for RoomCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomCipher")
            .field("chat_id", &self.chat_id)
            .finish_non_exhaustive()
    }
}

impl RoomCipher {
    pub fn new(chat_id: impl Into<String>, keys: Arc<dyn ChatKeys>) -> Self {
        Self {
            chat_id: chat_id.into(),
            keys,
            sealed: AtomicU64::new(0),
        }
    }

    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }

    /// The room name prefix this cipher binds to (`e2e1`).
    pub fn room(&self) -> &'static str {
        ROOM
    }

    /// Whether this device can write to the room now.
    pub fn can_write(&self) -> bool {
        self.keys.write_key().is_some()
    }

    /// Whether this device holds any key of the chat.
    pub fn can_read(&self) -> bool {
        !self.keys.read_keys().is_empty()
    }

    /// The id of the key new rows are sealed with.
    pub fn write_key_id(&self) -> Option<cypher_e2e::KeyId> {
        self.keys.write_key().map(|key| key.id())
    }

    pub fn rows_sealed(&self) -> u64 {
        self.sealed.load(Ordering::Relaxed)
    }

    pub fn refresh(&self) {
        self.keys.refresh();
    }

    /// Seal a pushed row. `device` is this device's id as the room records
    /// it (the hello's `device`, the HTTP push's `?device=`).
    pub fn seal_row(&self, batch_id: &str, device: &str, update: &[u8]) -> Option<Vec<u8>> {
        let key = self.keys.write_key()?;
        self.sealed.fetch_add(1, Ordering::Relaxed);
        Some(envelope::seal(
            &key,
            &Binding::Row {
                chat_id: &self.chat_id,
                room: ROOM,
                batch_id,
                device,
            },
            update,
        ))
    }

    /// Seal an ephemeral streaming delta (`FRAME.stream`, 0x0c) as a `"row"`
    /// envelope bound to [`EPHEMERAL_STREAM_BATCH_ID`] and `device`.
    pub fn seal_stream(&self, device: &str, update: &[u8]) -> Option<Vec<u8>> {
        self.seal_row(EPHEMERAL_STREAM_BATCH_ID, device, update)
    }

    /// Open an ephemeral streaming delta (`FRAME.stream`, 0x0c) bound to
    /// [`EPHEMERAL_STREAM_BATCH_ID`] and the frame's `device`.
    pub fn open_stream(&self, device: &str, sealed: &[u8]) -> Result<Vec<u8>, Refusal> {
        self.open_row(EPHEMERAL_STREAM_BATCH_ID, device, sealed)
    }

    /// Open a row with the keys held, refreshing them once on an unknown
    /// key id.
    fn open_with_refresh(&self, binding: &Binding, sealed: &[u8]) -> Result<Vec<u8>, Refusal> {
        match envelope::open(&self.keys.read_keys(), binding, sealed) {
            Err(Refusal::UnknownKey) => {
                self.keys.refresh();
                envelope::open(&self.keys.read_keys(), binding, sealed)
            }
            other => other,
        }
    }

    /// Open a row read from the room: the `row` frame's `batchId` and
    /// `device` are the binding.
    pub fn open_row(
        &self,
        batch_id: &str,
        device: &str,
        sealed: &[u8],
    ) -> Result<Vec<u8>, Refusal> {
        self.open_with_refresh(
            &Binding::Row {
                chat_id: &self.chat_id,
                room: ROOM,
                batch_id,
                device,
            },
            sealed,
        )
    }

    /// Open the frontier the `state` frame advertises for the checkpoint
    /// covering `seq_covered`.
    pub fn open_frontier(&self, seq_covered: u64, sealed: &[u8]) -> Result<OpenFrontier, Refusal> {
        let plaintext = self.open_with_refresh(
            &Binding::Frontier {
                chat_id: &self.chat_id,
                room: ROOM,
                seq_covered,
            },
            sealed,
        )?;
        let body = envelope::parse_frontier(&plaintext)?;
        Ok(OpenFrontier {
            checkpoint_id: body.checkpoint_id,
            frontier: body.frontier.to_vec(),
        })
    }

    /// Open a downloaded checkpoint and check it against the frontier the
    /// `state` frame advertised (`None` when that frontier didn't open:
    /// the pair can't be confirmed, so it counts as torn). Returns the Loro
    /// snapshot.
    pub fn open_checkpoint(
        &self,
        seq_covered: u64,
        sealed: &[u8],
        advertised: Option<&OpenFrontier>,
    ) -> Result<Vec<u8>, Refusal> {
        let plaintext = self.open_with_refresh(
            &Binding::Checkpoint {
                chat_id: &self.chat_id,
                room: ROOM,
                seq_covered,
            },
            sealed,
        )?;
        let body = envelope::parse_checkpoint(&plaintext)?;
        let advertised = advertised.ok_or(Refusal::TornCheckpoint)?;
        envelope::same_checkpoint(
            &body,
            &envelope::FrontierBody {
                checkpoint_id: advertised.checkpoint_id,
                frontier: &advertised.frontier,
            },
        )?;
        Ok(body.snapshot.to_vec())
    }

    /// Seal a checkpoint covering `seq_covered`: a fresh `checkpointId`
    /// pairs the body with its frontier.
    pub fn seal_checkpoint(
        &self,
        seq_covered: u64,
        frontier: &[u8],
        snapshot: &[u8],
    ) -> Option<SealedCheckpoint> {
        let key = self.keys.write_key()?;
        let checkpoint_id = envelope::new_checkpoint_id();
        let body = envelope::seal(
            &key,
            &Binding::Checkpoint {
                chat_id: &self.chat_id,
                room: ROOM,
                seq_covered,
            },
            &envelope::checkpoint_plaintext(&checkpoint_id, frontier, snapshot),
        );
        let frontier = envelope::seal(
            &key,
            &Binding::Frontier {
                chat_id: &self.chat_id,
                room: ROOM,
                seq_covered,
            },
            &envelope::frontier_plaintext(&checkpoint_id, frontier),
        );
        Some(SealedCheckpoint { body, frontier })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cipher(keys: Vec<ContentKey>) -> RoomCipher {
        RoomCipher::new("chat-1", Arc::new(StaticKeys(keys)))
    }

    #[test]
    fn rows_round_trip_and_are_bound_to_batch_and_device() {
        let key = ContentKey::generate();
        let c = cipher(vec![key]);
        let sealed = c.seal_row("b1", "dev-a", b"update").unwrap();
        assert_eq!(&sealed[..4], b"CYE1");
        assert_eq!(c.open_row("b1", "dev-a", &sealed).unwrap(), b"update");
        assert_eq!(
            c.open_row("b2", "dev-a", &sealed),
            Err(Refusal::FailedAuthentication)
        );
        assert_eq!(
            c.open_row("b1", "dev-b", &sealed),
            Err(Refusal::FailedAuthentication)
        );
        let other = RoomCipher::new("chat-2", Arc::new(StaticKeys(c.keys.read_keys())));
        assert_eq!(
            other.open_row("b1", "dev-a", &sealed),
            Err(Refusal::FailedAuthentication)
        );
        assert_eq!(
            c.open_row("b1", "dev-a", b"\x00\x01plain loro"),
            Err(Refusal::NotEnvelope)
        );
        assert_eq!(c.rows_sealed(), 1);
    }

    #[test]
    fn a_reader_without_the_writers_key_refreshes_once_then_refuses() {
        struct Counting(std::sync::atomic::AtomicUsize);
        impl ChatKeys for Counting {
            fn write_key(&self) -> Option<ContentKey> {
                None
            }
            fn read_keys(&self) -> Vec<ContentKey> {
                Vec::new()
            }
            fn refresh(&self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let writer = cipher(vec![ContentKey::generate()]);
        let sealed = writer.seal_row("b", "d", b"x").unwrap();
        let keys = Arc::new(Counting(Default::default()));
        let reader = RoomCipher::new("chat-1", keys.clone());
        assert_eq!(reader.open_row("b", "d", &sealed), Err(Refusal::UnknownKey));
        assert_eq!(keys.0.load(Ordering::SeqCst), 1);
        assert!(
            reader.seal_row("b", "d", b"x").is_none(),
            "no key, no write"
        );
        assert!(!reader.can_read() && !reader.can_write());
    }

    #[test]
    fn checkpoints_pair_with_their_frontier() {
        let c = cipher(vec![ContentKey::generate()]);
        let sealed = c.seal_checkpoint(7, b"vv", b"snapshot").unwrap();
        let frontier = c.open_frontier(7, &sealed.frontier).unwrap();
        assert_eq!(frontier.frontier, b"vv");
        assert_eq!(
            c.open_checkpoint(7, &sealed.body, Some(&frontier)).unwrap(),
            b"snapshot"
        );
        // Another seq: the binding fails.
        assert_eq!(
            c.open_frontier(8, &sealed.frontier),
            Err(Refusal::FailedAuthentication)
        );
        // A checkpoint replaced between the state frame and the download.
        let newer = c.seal_checkpoint(7, b"vv", b"snapshot").unwrap();
        assert_eq!(
            c.open_checkpoint(7, &newer.body, Some(&frontier)),
            Err(Refusal::TornCheckpoint)
        );
        assert_eq!(
            c.open_checkpoint(7, &newer.body, None),
            Err(Refusal::TornCheckpoint)
        );
    }

    #[test]
    fn a_rotated_key_writes_and_old_rows_still_open() {
        let old = ContentKey::generate();
        let new = ContentKey::generate();
        let before = cipher(vec![old.clone()])
            .seal_row("b1", "d", b"old")
            .unwrap();
        let c = cipher(vec![old, new.clone()]);
        let after = c.seal_row("b2", "d", b"new").unwrap();
        assert_eq!(&after[8..16], &new.id());
        assert_eq!(c.open_row("b1", "d", &before).unwrap(), b"old");
        assert_eq!(c.open_row("b2", "d", &after).unwrap(), b"new");
    }

    #[test]
    fn ephemeral_stream_round_trips_as_row_envelope_and_separates_from_durable_rows() {
        let key = ContentKey::generate();
        let c = cipher(vec![key]);
        let sealed = c.seal_stream("dev-a", b"live delta").unwrap();
        assert_eq!(&sealed[..4], b"CYE1");
        assert_eq!(sealed[5], cypher_e2e::envelope::Kind::Row.byte());
        assert_eq!(c.open_stream("dev-a", &sealed).unwrap(), b"live delta");
        assert_eq!(
            c.open_stream("dev-b", &sealed),
            Err(Refusal::FailedAuthentication)
        );
        // Domain-separated from durable UUID batch ids.
        assert_eq!(
            c.open_row("550e8400-e29b-41d4-a716-446655440000", "dev-a", &sealed),
            Err(Refusal::FailedAuthentication)
        );
    }
}
