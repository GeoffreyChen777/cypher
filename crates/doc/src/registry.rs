//! Workspace registry — the client side of the row-table sidebar sync that
//! replaces the Loro workspace doc (docs/design/registry-sync.md).
//!
//! [`RegistryDoc`] is a local replica of the per-user registry room:
//! - `authoritative` rows — the server's truth, replaced wholesale by `state`/
//!   `rows` frames (the server merges; clients never re-merge server rows);
//! - `pending` op batches — local writes not yet acked, replayed over the
//!   authoritative rows for every read (optimistic overlay), re-pushed on
//!   reconnect (idempotent by strict-`>` clock compare);
//! - an HLC clock stamping every local write.
//!
//! The row/op merge core lives in `registry/core.rs` and is mirrored by the
//! edge and iOS clients; [`RegistryDoc`] layers the replica on top of it.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use cypher_proto::{
    Bot, Chat, ChatConfig, ChatHome, Device, Session, Space, SubagentRun, SubagentRunStatus,
};

use crate::schema::DocError;

mod core;
mod rows;
mod sealing;

pub use sealing::{NewRow, RowKeys, Sealer};

pub use core::{FINAL_TOMBSTONE_KINDS, OpKind, RegistryRow, RowOp, apply_op, tombstone_is_final};
pub(crate) use core::{HlcClock, row_to_seed_op};
pub use rows::{DeletedDevice, DeletedSpace, WorkspaceState};

/// A partial bot edit ([`RegistryDoc::update_bot`]): `None` leaves a field
/// alone; `Some(None)` clears an optional one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<cypher_proto::BotScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<cypher_proto::BotCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plans: Option<cypher_proto::PlanSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_choice: Option<cypher_proto::SessionChoice>,
    /// When the workspace chat starts a new topic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topics: Option<cypher_proto::TopicSettings>,
}

/// Row kinds — the four sidebar tables, plus agent-bot definitions.
pub(crate) const KIND_DEVICES: &str = "devices";
pub(crate) const KIND_SPACES: &str = "spaces";
pub(crate) const KIND_CHATS: &str = "chats";
pub(crate) const KIND_SESSIONS: &str = "sessions";
pub(crate) const KIND_BOTS: &str = "bots";

/// Snapshot row id in the local `DocsStore` for the persisted registry state.
pub const REGISTRY_DOC_ID: &str = "registry1";

// ── pending batches ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingBatch {
    pub batch: String,
    pub ops: Vec<RowOp>,
    /// True while the batch is in flight on the CURRENT connection (cleared
    /// on disconnect so reconnects re-push). Not persisted meaningfully — a
    /// restart implies a fresh connection.
    #[serde(default, skip_serializing)]
    pub in_flight: bool,
}

/// Whether applying `old` then `newer` always equals applying `newer` alone,
/// so an unsent `old` can be dropped. Holds when `newer` is the later write
/// (same device, monotonic HLC) to the same row, sets every field `old` sets,
/// and can't differ on row existence: an upsert overrides an upsert or
/// update, an update only another update (an update never creates or revives,
/// so it can't stand in for a creating upsert). Per-field clock overrides
/// (re-seeds) keep their exact clocks and are never dropped.
fn op_shadows(newer: &RowOp, old: &RowOp) -> bool {
    if newer.kind != old.kind
        || newer.id != old.id
        || newer.clocks.is_some()
        || old.clocks.is_some()
        || newer.hlc <= old.hlc
    {
        return false;
    }
    let ops_compatible = matches!(
        (old.op, newer.op),
        (OpKind::Upsert | OpKind::Update, OpKind::Upsert) | (OpKind::Update, OpKind::Update)
    );
    match (&old.set, &newer.set) {
        (Some(old_set), Some(new_set)) if ops_compatible => {
            old_set.keys().all(|field| new_set.contains_key(field))
        }
        _ => false,
    }
}

// ── the doc ─────────────────────────────────────────────────────────────────

/// What [`RegistryDoc::apply_state`] decided about a `state` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateOutcome {
    /// Delta applied over existing authoritative rows.
    Delta,
    /// Full state replaced local authoritative rows.
    Replaced,
    /// The server is BEHIND this client (wiped/reset storage): local rows were
    /// kept and a re-seed batch was enqueued. The caller must push pending.
    Reseeded,
}

/// Persisted cursor-integrity epoch. Bumping this forces old snapshots to
/// perform one full resync after upgrading from a client that could advance
/// over unapplied registry rows.
const CURRENT_RESYNC_EPOCH: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedState {
    v: u32,
    /// Snapshots written before the cursor-contiguity fix default to zero.
    #[serde(default)]
    resync_epoch: u32,
    device_id: String,
    server_seq: u64,
    gc_floor: u64,
    clock: HlcClock,
    rows: Vec<RegistryRow>,
    pending: Vec<PendingBatch>,
}

/// [`PersistedState`] minus rows and pending — the `meta` item of
/// [`RegistryDoc::to_items`].
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedMeta {
    v: u32,
    #[serde(default)]
    resync_epoch: u32,
    device_id: String,
    server_seq: u64,
    gc_floor: u64,
    clock: HlcClock,
}

const ITEM_META: &str = "meta";
const ITEM_PENDING: &str = "pending";
const ITEM_ROW_PREFIX: &str = "row/";

/// The local registry replica. Pure data — no I/O, no async; the transport
/// (`cypher_sync::RegistryClient`) and the engine host drive it under a lock.
pub struct RegistryDoc {
    device_id: String,
    /// kind → id → row (server truth).
    authoritative: HashMap<String, HashMap<String, RegistryRow>>,
    server_seq: u64,
    gc_floor: u64,
    clock: HlcClock,
    pending: Vec<PendingBatch>,
    /// Bumped on every mutation (local or applied) — the engine host converts
    /// this into watch-channel publishes and snapshot debounces.
    generation: u64,
    /// Pending batches held back from the server ([`Self::take_pushable`]),
    /// so each is reported once per process.
    held_back: std::collections::HashSet<String>,
    /// Opens the keys of encrypted rows (docs/design/e2e-chats.md §6);
    /// `None` until the engine sets one: encrypted rows then read as their
    /// stand-ins and their sealed fields aren't written.
    sealer: Option<std::sync::Arc<dyn Sealer>>,
    /// Encrypted rows whose plain field holds a newer write than its sealed
    /// one (a shipped client's rename, §6.2), found by reads; a key holder
    /// seals them again ([`Self::reseal_due`]).
    reseal: std::sync::Mutex<std::collections::BTreeSet<(String, String)>>,
    /// Sealed values this device wrote while it couldn't seal them (no
    /// sealer yet at boot, or no write key for the row): kind/id → field →
    /// value. Written sealed as soon as a key opens ([`Self::write_held`]);
    /// a later write of the field replaces its entry. Memory only: a
    /// restarted engine writes its state again.
    held: BTreeMap<(String, String), BTreeMap<String, HeldValue>>,
}

/// A sealed value waiting for its row's key.
#[derive(Debug, Clone)]
struct HeldValue {
    value: Value,
    /// The field's clock on the row when it was held. Another writer's
    /// newer write of the field wins over the held value.
    clock: Option<String>,
}

/// The newest clock of `field` on `row`, plain or sealed.
fn field_clock(row: &RegistryRow, field: &str) -> Option<String> {
    let plain = row.clocks.get(field);
    let sealed = row.clocks.get(&cypher_e2e::fields::sealed_name(field));
    plain.max(sealed).cloned()
}

impl RegistryDoc {
    pub fn new(device_id: impl Into<String>) -> Self {
        Self {
            device_id: device_id.into(),
            authoritative: HashMap::new(),
            server_seq: 0,
            gc_floor: 0,
            clock: HlcClock::default(),
            pending: Vec::new(),
            generation: 0,
            held_back: Default::default(),
            sealer: None,
            reseal: Default::default(),
            held: BTreeMap::new(),
        }
    }

    /// Give the replica the engine's key opener: from now on encrypted rows
    /// read as plaintext (when this device holds their keys) and writes to
    /// them are sealed.
    /// Sealed values written before it are written now, where a key opens.
    pub fn set_sealer(&mut self, sealer: std::sync::Arc<dyn Sealer>) {
        self.sealer = Some(sealer);
        self.generation += 1;
        self.write_held();
    }

    /// Whether a sealer is set.
    pub fn has_sealer(&self) -> bool {
        self.sealer.is_some()
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// Sync cursor: the last server seq this replica has fully applied.
    pub fn cursor(&self) -> u64 {
        self.server_seq
    }

    /// Monotonic local change counter (any mutation bumps it).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    // ── persistence ─────────────────────────────────────────────────────────

    pub fn to_bytes(&self) -> Result<Vec<u8>, DocError> {
        let rows = self
            .authoritative
            .values()
            .flat_map(|m| m.values().cloned())
            .collect();
        let state = PersistedState {
            v: 1,
            resync_epoch: CURRENT_RESYNC_EPOCH,
            device_id: self.device_id.clone(),
            server_seq: self.server_seq,
            gc_floor: self.gc_floor,
            clock: self.clock.clone(),
            rows,
            pending: self.pending.clone(),
        };
        Ok(serde_json::to_vec(&state)?)
    }

    /// The replica as independent `(key, bytes)` items — one per row plus
    /// `meta` and `pending` — so a store can rewrite only the items that
    /// changed. Rows are a few hundred bytes each; the whole replica is
    /// routinely ~1MB, and it changes on every heartbeat.
    pub fn to_items(&self) -> Result<Vec<(String, Vec<u8>)>, DocError> {
        let meta = PersistedMeta {
            v: 1,
            resync_epoch: CURRENT_RESYNC_EPOCH,
            device_id: self.device_id.clone(),
            server_seq: self.server_seq,
            gc_floor: self.gc_floor,
            clock: self.clock.clone(),
        };
        let mut items =
            Vec::with_capacity(self.authoritative.values().map(HashMap::len).sum::<usize>() + 2);
        items.push((ITEM_META.to_string(), serde_json::to_vec(&meta)?));
        items.push((ITEM_PENDING.to_string(), serde_json::to_vec(&self.pending)?));
        for (kind, rows) in &self.authoritative {
            for (id, row) in rows {
                items.push((
                    format!("{ITEM_ROW_PREFIX}{kind}/{id}"),
                    serde_json::to_vec(row)?,
                ));
            }
        }
        Ok(items)
    }

    /// Inverse of [`Self::to_items`]; `None` when there is no `meta` item
    /// (nothing stored in this form).
    pub fn from_items(
        items: impl IntoIterator<Item = (String, Vec<u8>)>,
        device_id: &str,
    ) -> Result<Option<Self>, DocError> {
        let mut meta: Option<PersistedMeta> = None;
        let mut pending = Vec::new();
        let mut rows = Vec::new();
        for (key, bytes) in items {
            if key == ITEM_META {
                meta = Some(serde_json::from_slice(&bytes)?);
            } else if key == ITEM_PENDING {
                pending = serde_json::from_slice(&bytes)?;
            } else if key.starts_with(ITEM_ROW_PREFIX) {
                rows.push(serde_json::from_slice(&bytes)?);
            }
        }
        let Some(meta) = meta else {
            return Ok(None);
        };
        Self::from_state(
            PersistedState {
                v: meta.v,
                resync_epoch: meta.resync_epoch,
                device_id: meta.device_id,
                server_seq: meta.server_seq,
                gc_floor: meta.gc_floor,
                clock: meta.clock,
                rows,
                pending,
            },
            device_id,
        )
        .map(Some)
    }

    pub fn from_bytes(bytes: &[u8], device_id: &str) -> Result<Self, DocError> {
        Self::from_state(serde_json::from_slice(bytes)?, device_id)
    }

    fn from_state(state: PersistedState, device_id: &str) -> Result<Self, DocError> {
        if state.v != 1 {
            return Err(DocError::Schema(format!(
                "unknown registry snapshot version {}",
                state.v
            )));
        }
        let mut doc = Self::new(device_id);
        // One-shot healing resync: a pre-fix snapshot may have a cursor that
        // jumped over rows this replica never applied. Resetting it forces
        // the next hello to request the missing history; local rows remain
        // available and the normal full-state path can re-seed local-only
        // values.
        doc.server_seq = if state.resync_epoch < CURRENT_RESYNC_EPOCH {
            0
        } else {
            state.server_seq
        };
        doc.gc_floor = state.gc_floor;
        doc.clock = state.clock;
        doc.pending = state.pending;
        for row in state.rows {
            doc.authoritative
                .entry(row.kind.clone())
                .or_default()
                .insert(row.id.clone(), row);
        }
        Ok(doc)
    }

    // ── server frames ───────────────────────────────────────────────────────

    /// Apply a hello `state` frame. See [`StateOutcome`] for the three shapes.
    pub fn apply_state(
        &mut self,
        seq: u64,
        full: bool,
        gc_floor: u64,
        rows: Vec<RegistryRow>,
    ) -> StateOutcome {
        self.generation += 1;
        if !full {
            for row in rows {
                self.put_authoritative(row);
            }
            self.server_seq = seq;
            self.gc_floor = gc_floor;
            return StateOutcome::Delta;
        }
        if seq < self.server_seq {
            // The server lost state (reset/wipe). Local rows are the only
            // copy: keep them and re-seed the server with ORIGINAL clocks.
            let seed: Vec<RowOp> = self
                .authoritative
                .values()
                .flat_map(|m| m.values())
                .map(row_to_seed_op)
                .collect();
            for row in rows {
                self.put_authoritative(row);
            }
            self.server_seq = seq;
            self.gc_floor = gc_floor;
            if !seed.is_empty() {
                self.enqueue_ops(seed);
            }
            return StateOutcome::Reseeded;
        }
        // Full replace — but local-only rows the server never saw (e.g. it
        // GC-jumped our cursor while we held unseeded rows) re-seed too.
        let mut incoming: HashMap<String, HashMap<String, RegistryRow>> = HashMap::new();
        for row in rows {
            incoming
                .entry(row.kind.clone())
                .or_default()
                .insert(row.id.clone(), row);
        }
        let mut seed: Vec<RowOp> = Vec::new();
        for (kind, by_id) in &self.authoritative {
            for (id, row) in by_id {
                if !incoming.get(kind).is_some_and(|m| m.contains_key(id)) {
                    seed.push(row_to_seed_op(row));
                }
            }
        }
        self.authoritative = incoming;
        self.server_seq = seq;
        self.gc_floor = gc_floor;
        if seed.is_empty() {
            StateOutcome::Replaced
        } else {
            self.enqueue_ops(seed);
            StateOutcome::Reseeded
        }
    }

    /// Apply a `rows` broadcast (merged truth for the touched rows).
    ///
    /// Returns `false` when the broadcast jumped over a sequence gap. The
    /// touched rows are still retained as useful authoritative data, but the
    /// cursor remains at the last contiguous sequence so the transport can
    /// reconnect and backfill the missing rows.
    pub fn apply_rows(&mut self, seq: u64, rows: Vec<RegistryRow>) -> bool {
        self.generation += 1;
        for row in rows {
            self.put_authoritative(row);
        }
        if seq > self.server_seq + 1 {
            return false;
        }
        if seq > self.server_seq {
            self.server_seq = seq;
        }
        true
    }

    /// Retire an acked batch; returns whether it existed.
    ///
    /// The ACK's sequence is the position of this device's own batch. It does
    /// not prove that interleaved rows from other devices were received, so
    /// it must never advance the sync cursor.
    pub fn ack_batch(&mut self, batch: &str, _seq: u64) -> bool {
        let before = self.pending.len();
        self.pending.retain(|b| b.batch != batch);
        if self.pending.len() != before {
            self.generation += 1;
            true
        } else {
            false
        }
    }

    /// Batches to push: everything not already in flight on this connection,
    /// but for a batch the Edge is certain to refuse.
    ///
    /// The Edge rejects a whole batch when one op is over its size cap
    /// ([`EDGE_OP_MAX_UNITS`]), and its error names no batch, so the client
    /// can't retire it: it was pushed, and refused, on every connect for
    /// good. Such a batch is never pushed. While it still shows something
    /// locally (the overlay reads pending ops) it is kept; once the stored
    /// rows override every op of it, nothing reads it any more and it goes.
    pub fn take_pushable(&mut self) -> Vec<PendingBatch> {
        let authoritative = &self.authoritative;
        let held_back = &mut self.held_back;
        let mut retired = false;
        self.pending.retain(|batch| {
            if batch.in_flight {
                return true;
            }
            let Some(oversize) = batch.ops.iter().find(|op| op_units(op) > EDGE_OP_MAX_UNITS)
            else {
                return true;
            };
            let shows = batch.ops.iter().any(|op| {
                let row = authoritative.get(&op.kind).and_then(|m| m.get(&op.id));
                apply_op(row, op).1
            });
            if !shows {
                tracing::warn!(
                    kind = %oversize.kind,
                    id = %oversize.id,
                    units = op_units(oversize),
                    "registry: dropped an unsendable write that later ones replaced"
                );
                held_back.remove(&batch.batch);
                retired = true;
            } else if held_back.insert(batch.batch.clone()) {
                tracing::warn!(
                    kind = %oversize.kind,
                    id = %oversize.id,
                    units = op_units(oversize),
                    "registry: a write is over the server's size cap; kept on this device only"
                );
            }
            shows
        });
        if retired {
            self.generation += 1;
        }
        let mut out = Vec::new();
        for batch in &mut self.pending {
            if !batch.in_flight && !self.held_back.contains(&batch.batch) {
                batch.in_flight = true;
                out.push(batch.clone());
            }
        }
        out
    }

    /// Connection dropped: everything unacked becomes pushable again.
    pub fn mark_disconnected(&mut self) {
        for batch in &mut self.pending {
            batch.in_flight = false;
        }
    }

    fn put_authoritative(&mut self, row: RegistryRow) {
        self.authoritative
            .entry(row.kind.clone())
            .or_default()
            .insert(row.id.clone(), row);
    }

    // ── local writes ────────────────────────────────────────────────────────

    fn now_ms() -> i64 {
        Utc::now().timestamp_millis()
    }

    fn next_hlc(&mut self) -> String {
        let device = self.device_id.clone();
        self.clock.next(Self::now_ms(), &device)
    }

    fn enqueue_ops(&mut self, mut ops: Vec<RowOp>) {
        if ops.is_empty() {
            return;
        }
        // The registry room rejects any batch over its op cap (500), and a
        // rejected batch is a PERMANENT wedge: error frames carry no batch
        // id, so the client can never retire it — it replays and fails on
        // every reconnect, and every write queued behind it (session-status
        // rows included) never propagates again. `delete_space` on a
        // ≥250-chat space minted exactly such a batch. Chunk here so no
        // writer can ever produce one; chunks apply in order, each
        // atomically (only cross-chunk atomicity is given up).
        const MAX_OPS_PER_BATCH: usize = 400;
        self.generation += 1;
        // An unsent batch every op of which a new op fully overrides can
        // never matter again: drop it. Without this, every write queued while
        // nothing acks (offline, a stuck room) was kept forever — a session
        // heartbeat every 30s grew `pending` (persisted, and replayed by every
        // overlay read) by thousands of batches a day.
        // Newest first, so a batch that stays pins its rows: an older write
        // to a row a kept later op still touches must stay too, or that op
        // (an update, say) would apply to a row its dropped create never made.
        let mut pinned: std::collections::HashSet<(String, String)> = Default::default();
        let mut keep = vec![true; self.pending.len()];
        for (ix, batch) in self.pending.iter().enumerate().rev() {
            let shadowed = !batch.in_flight
                && batch.ops.iter().all(|old| {
                    ops.iter().any(|new| op_shadows(new, old))
                        && !pinned.contains(&(old.kind.clone(), old.id.clone()))
                });
            if shadowed {
                keep[ix] = false;
            } else {
                pinned.extend(batch.ops.iter().map(|op| (op.kind.clone(), op.id.clone())));
            }
        }
        let mut keep = keep.into_iter();
        self.pending.retain(|_| keep.next().unwrap_or(true));
        while !ops.is_empty() {
            let tail = if ops.len() > MAX_OPS_PER_BATCH {
                ops.split_off(MAX_OPS_PER_BATCH)
            } else {
                Vec::new()
            };
            // Batch ids only need device-lifetime uniqueness; the HLC of a
            // fresh tick provides exactly that without a rng dependency.
            let batch = format!("b-{}", self.next_hlc());
            self.pending.push(PendingBatch {
                batch,
                ops,
                in_flight: false,
            });
            ops = tail;
        }
    }

    /// Edge-less replicas: no server will ever ack, so fold every pending op
    /// straight into the local rows (what the overlay already shows) instead
    /// of keeping it queued. Returns whether anything was folded.
    pub fn settle_pending_locally(&mut self) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        for batch in std::mem::take(&mut self.pending) {
            for op in &batch.ops {
                let current = self.authoritative.get(&op.kind).and_then(|m| m.get(&op.id));
                if let (Some(next), _) = apply_op(current, op) {
                    self.put_authoritative(next);
                }
            }
        }
        self.generation += 1;
        true
    }

    fn write(&mut self, kind: &str, id: &str, op: OpKind, set: BTreeMap<String, Value>) {
        let set = self.seal_for_write(kind, id, set);
        self.write_raw(kind, id, op, set);
    }

    /// [`Self::write`] of an already sealed (or never sealed) set.
    fn write_raw(&mut self, kind: &str, id: &str, op: OpKind, set: BTreeMap<String, Value>) {
        let hlc = self.next_hlc();
        self.enqueue_ops(vec![RowOp {
            kind: kind.to_string(),
            id: id.to_string(),
            op,
            set: Some(set),
            hlc,
            clocks: None,
        }]);
    }

    fn probe_op_units(
        &self,
        kind: &str,
        id: &str,
        op: OpKind,
        set: &BTreeMap<String, Value>,
    ) -> usize {
        let probe = RowOp {
            kind: kind.to_string(),
            id: id.to_string(),
            op,
            set: Some(set.clone()),
            // Fixed-width HLC for this device: `{13}-{6}-{device_id}`.
            hlc: format!("0000000000000-000000-{}", self.device_id),
            clocks: None,
        };
        op_units(&probe)
    }

    fn fits_record_and_edge(
        &self,
        kind: &str,
        id: &str,
        op: OpKind,
        set: &BTreeMap<String, Value>,
    ) -> bool {
        check_record(kind, id, set).is_ok()
            && self.probe_op_units(kind, id, op, set) <= EDGE_OP_MAX_UNITS
    }

    /// Pack an already-sealed field map into one or more per-op chunks that
    /// each stay under [`RECORD_MAX_BYTES`] (or, for a single atomic field
    /// group, under [`EDGE_OP_MAX_UNITS`]).
    fn pack_sealed_chunks(
        &self,
        kind: &str,
        id: &str,
        op: OpKind,
        set: BTreeMap<String, Value>,
    ) -> PackedSealedChunks {
        if set.is_empty() {
            return PackedSealedChunks::default();
        }
        if self.fits_record_and_edge(kind, id, op, &set) {
            return PackedSealedChunks {
                chunks: vec![set],
                skipped: Vec::new(),
            };
        }
        let groups = partition_sealed_groups(kind, set);
        let mut chunks: Vec<BTreeMap<String, Value>> = Vec::new();
        let mut skipped: Vec<(Vec<String>, usize)> = Vec::new();
        let mut current: BTreeMap<String, Value> = BTreeMap::new();
        for group in groups {
            let chunk_op = if chunks.is_empty() && current.is_empty() {
                op
            } else if op == OpKind::Upsert {
                OpKind::Update
            } else {
                op
            };
            let single_units = self.probe_op_units(kind, id, chunk_op, &group);
            if single_units > EDGE_OP_MAX_UNITS {
                skipped.push((group.keys().cloned().collect(), single_units));
                continue;
            }
            if !current.is_empty() {
                let mut candidate = current.clone();
                candidate.extend(group.iter().map(|(k, v)| (k.clone(), v.clone())));
                let merge_op = if chunks.is_empty() {
                    op
                } else if op == OpKind::Upsert {
                    OpKind::Update
                } else {
                    op
                };
                if self.fits_record_and_edge(kind, id, merge_op, &candidate) {
                    current = candidate;
                    continue;
                }
                chunks.push(std::mem::take(&mut current));
            }
            current = group;
        }
        if !current.is_empty() {
            chunks.push(current);
        }
        PackedSealedChunks { chunks, skipped }
    }

    fn enqueue_chunks(
        &mut self,
        kind: &str,
        id: &str,
        op: OpKind,
        chunks: Vec<BTreeMap<String, Value>>,
    ) -> bool {
        if chunks.is_empty() {
            return false;
        }
        let mut ops = Vec::with_capacity(chunks.len());
        for (index, chunk) in chunks.into_iter().enumerate() {
            let chunk_op = if index == 0 || op != OpKind::Upsert {
                op
            } else {
                OpKind::Update
            };
            let hlc = self.next_hlc();
            ops.push(RowOp {
                kind: kind.to_string(),
                id: id.to_string(),
                op: chunk_op,
                set: Some(chunk),
                hlc,
                clocks: None,
            });
        }
        self.enqueue_ops(ops);
        true
    }

    /// Write an already-sealed set, splitting per-field ops when the combined
    /// write exceeds [`RECORD_MAX_BYTES`] / [`EDGE_OP_MAX_UNITS`] and skipping
    /// any single field that exceeds [`EDGE_OP_MAX_UNITS`] on its own rather
    /// than enqueueing an unpushable batch. Returns `true` when at least one
    /// op was enqueued.
    fn write_sealed_ops(
        &mut self,
        kind: &str,
        id: &str,
        op: OpKind,
        set: BTreeMap<String, Value>,
    ) -> bool {
        let packed = self.pack_sealed_chunks(kind, id, op, set);
        for (fields, units) in packed.skipped {
            tracing::warn!(
                kind,
                row = id,
                ?fields,
                units,
                cap = EDGE_OP_MAX_UNITS,
                "e2e: skipped sealing a field over the Edge per-op cap to avoid wedging sync"
            );
        }
        self.enqueue_chunks(kind, id, op, packed.chunks)
    }

    /// Like [`Self::write_sealed_ops`], but fails with [`DocError::Schema`]
    /// before enqueueing anything if any single atomic field group exceeds
    /// [`EDGE_OP_MAX_UNITS`].
    fn write_checked_split(
        &mut self,
        kind: &str,
        id: &str,
        op: OpKind,
        set: BTreeMap<String, Value>,
    ) -> Result<(), DocError> {
        let packed = self.pack_sealed_chunks(kind, id, op, set);
        if let Some((fields, units)) = packed.skipped.into_iter().next() {
            return Err(DocError::Schema(format!(
                "{kind} row {id} field(s) {fields:?} is {units} characters after sealing; the \
                 registry op cap is {EDGE_OP_MAX_UNITS}"
            )));
        }
        self.enqueue_chunks(kind, id, op, packed.chunks);
        Ok(())
    }

    fn has_oversized_sealed_group(
        &self,
        kind: &str,
        id: &str,
        op: OpKind,
        sealed: &BTreeMap<String, Value>,
    ) -> bool {
        if self.fits_record_and_edge(kind, id, op, sealed) {
            return false;
        }
        partition_sealed_groups(kind, sealed.clone())
            .into_iter()
            .any(|group| !self.fits_record_and_edge(kind, id, op, &group))
    }

    /// Fit oversized fields of `kind` (`sessions`, `botWork`, `botExchanges`)
    /// before sealing when a single field group exceeds [`RECORD_MAX_BYTES`],
    /// so `reseal_row` and `write_held` can seal legacy rows cleanly instead
    /// of skipping them or enqueueing an unpushable batch.
    fn fit_oversized_fields(
        &self,
        kind: &str,
        id: &str,
        base_plain: &BTreeMap<String, Value>,
        key_row: Option<&sealing::KeyRow>,
        set: &mut BTreeMap<String, Value>,
    ) -> bool {
        if kind == KIND_SESSIONS {
            let Some(mut runs) = set
                .get("subagents")
                .and_then(|v| serde_json::from_value::<Vec<SubagentRun>>(v.clone()).ok())
            else {
                return false;
            };
            let mut changed = false;
            for _ in 0..4 {
                let single = BTreeMap::from([("subagents".to_string(), json!(&runs))]);
                let sealed_single =
                    sealing::seal_set(kind, id, single, key_row, self.sealer.as_ref()).set;
                if self.fits_record_and_edge(kind, id, OpKind::Update, &sealed_single) {
                    break;
                }
                let Ok(units) = json_units(&sealed_single) else {
                    break;
                };
                let Ok(list) = json_units(&runs) else {
                    break;
                };
                let over = (units + kind.len() + id.len()).saturating_sub(RECORD_MAX_BYTES);
                // Shrink plain list by at least the UTF-8/base64 sealed excess.
                let room = list.saturating_sub(over.max(1));
                let fitted = fit_subagents(&runs, room);
                if fitted == runs {
                    break;
                }
                runs = fitted;
                changed = true;
            }
            if changed && let Ok(value) = serde_json::to_value(&runs) {
                set.insert("subagents".into(), value);
            }
            return changed;
        }
        if kind == cypher_proto::KIND_BOT_WORK {
            let mut merged = base_plain.clone();
            merged.extend(set.iter().map(|(k, v)| (k.clone(), v.clone())));
            let Ok(mut work) = serde_json::from_value::<cypher_proto::BotWork>(Value::Object(
                merged.into_iter().collect(),
            )) else {
                return false;
            };
            work.clamp();
            let Ok(Value::Object(clamped)) = serde_json::to_value(&work) else {
                return false;
            };
            let mut changed = false;
            for (k, v) in set.iter_mut() {
                let next = clamped.get(k).cloned().unwrap_or(Value::Null);
                if *v != next {
                    *v = next;
                    changed = true;
                }
            }
            return changed;
        }
        if kind == cypher_proto::KIND_BOT_EXCHANGES {
            let mut merged = base_plain.clone();
            merged.extend(set.iter().map(|(k, v)| (k.clone(), v.clone())));
            let Ok(mut exchange) = serde_json::from_value::<cypher_proto::BotExchange>(
                Value::Object(merged.into_iter().collect()),
            ) else {
                return false;
            };
            exchange.clamp();
            let Ok(Value::Object(clamped)) = serde_json::to_value(&exchange) else {
                return false;
            };
            let mut changed = false;
            for (k, v) in set.iter_mut() {
                if cypher_proto::BotExchange::OWNER_FIELDS.contains(&k.as_str()) {
                    continue;
                }
                let next = clamped.get(k).cloned().unwrap_or(Value::Null);
                if *v != next {
                    *v = next;
                    changed = true;
                }
            }
            return changed;
        }
        false
    }

    fn delete_row_ops(&mut self, keys: &[(&str, &str)]) {
        let hlc = self.next_hlc();
        let ops = keys
            .iter()
            .map(|(kind, id)| RowOp {
                kind: (*kind).to_string(),
                id: (*id).to_string(),
                op: OpKind::Delete,
                set: None,
                hlc: hlc.clone(),
                clocks: None,
            })
            .collect();
        self.enqueue_ops(ops);
    }

    // ── overlay reads ───────────────────────────────────────────────────────

    /// The row as this device should display it: authoritative + pending
    /// ops, sealed fields opened.
    fn overlay_row(&self, kind: &str, id: &str) -> Option<RegistryRow> {
        let mut row = self.overlay_row_raw(kind, id)?;
        self.open_sealed(&mut row);
        Some(row)
    }

    /// Unseal `row` in place (§6.1); rows of plaintext chats pass through.
    fn open_sealed(&self, row: &mut RegistryRow) {
        let key_row = self.key_row(&row.kind, &row.id, &row.fields);
        if let Some(opened) = sealing::open_row(
            &row.kind,
            &row.id,
            &row.fields,
            &row.clocks,
            key_row.as_ref(),
            self.sealer.as_ref(),
        ) {
            if !opened.reseal.is_empty() {
                sealing::lock(&self.reseal).insert((row.kind.clone(), row.id.clone()));
            }
            row.fields = opened.fields;
        }
    }

    /// Where the key of `kind/id` lives, read from the raw rows (the `e2e`
    /// field is never sealed). `fields` are the row's own (or a write's),
    /// consulted first for its `e2e` and `botId`.
    fn key_row(
        &self,
        kind: &str,
        id: &str,
        fields: &BTreeMap<String, Value>,
    ) -> Option<sealing::KeyRow> {
        let (key_kind, key_id) = sealing::key_target(kind, id, fields).or_else(|| {
            // An update that doesn't carry `botId`: the stored row does.
            let stored = self.overlay_row_raw(kind, id)?;
            sealing::key_target(kind, id, &stored.fields)
        })?;
        let e2e = if key_kind == kind && key_id == id && fields.contains_key("e2e") {
            sealing::parse_e2e(fields.get("e2e"))
        } else {
            let row = self.overlay_row_raw(key_kind, &key_id)?;
            sealing::parse_e2e(row.fields.get("e2e"))
        }?;
        Some(sealing::KeyRow {
            kind: key_kind,
            id: key_id,
            e2e,
        })
    }

    /// `set` as it goes to the room: sealed when `kind/id` belongs to an
    /// encrypted chat or workspace. Without a key (no sealer yet, or none
    /// for the row) a cleared sealed field is still written and a value is
    /// held until a key opens ([`sealing::seal_set`], [`Self::write_held`]).
    fn seal_for_write(
        &mut self,
        kind: &str,
        id: &str,
        set: BTreeMap<String, Value>,
    ) -> BTreeMap<String, Value> {
        // Kinds with nothing sealed skip the key lookup.
        let Some(rule) = cypher_e2e::fields::rule(kind).filter(|rule| !rule.sealed.is_empty())
        else {
            return set;
        };
        let key_row = self.key_row(kind, id, &set);
        let set = self.drop_unopened_write_backs(kind, id, set, key_row.as_ref());
        let written: Vec<String> = set
            .keys()
            .filter(|field| rule.sealed_field(field).is_some())
            .cloned()
            .collect();
        let sealed = sealing::seal_set(kind, id, set, key_row.as_ref(), self.sealer.as_ref());
        self.note_held(kind, id, &written, sealed.held);
        sealed.set
    }

    /// Without a write key, a value for a sealed field this device can't
    /// open, whose stand-in is the one the row shows, is what a read gave
    /// written back (a typed read-modify-write of the row; re-encoding may
    /// add defaults, so it needn't equal the stand-in byte for byte). It
    /// carries nothing new, and held and sealed later it would replace the
    /// real value: it is left out. A new value (a new question's id) still
    /// differs in its stand-in and waits for the key.
    fn drop_unopened_write_backs(
        &self,
        kind: &str,
        id: &str,
        mut set: BTreeMap<String, Value>,
        key_row: Option<&sealing::KeyRow>,
    ) -> BTreeMap<String, Value> {
        if sealing::can_write(key_row, self.sealer.as_ref()) {
            return set;
        }
        let (Some(rule), Some(raw)) = (
            cypher_e2e::fields::rule(kind),
            self.overlay_row_raw(kind, id),
        ) else {
            return set;
        };
        let Some(opened) = sealing::open_row(
            kind,
            id,
            &raw.fields,
            &raw.clocks,
            key_row,
            self.sealer.as_ref(),
        ) else {
            return set;
        };
        for field in &opened.unopened {
            let (Some(sealed), Some(value)) = (rule.sealed_field(field), set.get(field)) else {
                continue;
            };
            let shown = opened.fields.get(field).cloned().unwrap_or(Value::Null);
            if !value.is_null() && sealed.stand_in.of(value) == sealed.stand_in.of(&shown) {
                tracing::debug!(
                    kind,
                    row = id,
                    field,
                    "e2e: a sealed field written back as read without its key is left out"
                );
                set.remove(field);
            }
        }
        set
    }

    /// A write of `written` (sealed fields) to `kind/id` replaces what was
    /// held for them; `held` is what of it waits for a key now.
    fn note_held(
        &mut self,
        kind: &str,
        id: &str,
        written: &[String],
        held: BTreeMap<String, Value>,
    ) {
        let row = (kind.to_string(), id.to_string());
        if held.is_empty() && !self.held.contains_key(&row) {
            return;
        }
        let raw = self.overlay_row_raw(kind, id);
        let entry = self.held.entry(row.clone()).or_default();
        for field in written {
            entry.remove(field);
        }
        for (field, value) in held {
            let clock = raw.as_ref().and_then(|raw| field_clock(raw, &field));
            entry.insert(field, HeldValue { value, clock });
        }
        if entry.is_empty() {
            self.held.remove(&row);
        }
    }

    /// Write, sealed, the values held for want of a key (see
    /// [`Self::seal_for_write`]) whose rows now have one. A held value
    /// another device's write of the field has replaced since is dropped;
    /// rows still without a key keep theirs. Returns the rows written.
    pub fn write_held(&mut self) -> usize {
        let rows: Vec<(String, String)> = self.held.keys().cloned().collect();
        let mut written = 0;
        for row in rows {
            let (kind, id) = (row.0.as_str(), row.1.as_str());
            let Some(raw) = self.overlay_row_raw(kind, id) else {
                self.held.remove(&row);
                continue;
            };
            let set: BTreeMap<String, Value> = self
                .held
                .get(&row)
                .into_iter()
                .flatten()
                .filter(|(field, held)| field_clock(&raw, field) == held.clock)
                .map(|(field, held)| (field.clone(), held.value.clone()))
                .collect();
            if set.is_empty() {
                self.held.remove(&row);
                continue;
            }
            let key_row = self.key_row(kind, id, &raw.fields);
            if !sealing::can_write(key_row.as_ref(), self.sealer.as_ref()) {
                continue;
            }
            let mut set = set;
            let mut sealed = sealing::seal_set(
                kind,
                id,
                set.clone(),
                key_row.as_ref(),
                self.sealer.as_ref(),
            );
            if !sealed.held.is_empty() {
                continue;
            }
            if self.has_oversized_sealed_group(kind, id, OpKind::Update, &sealed.set) {
                let base_plain = sealing::open_row(
                    kind,
                    id,
                    &raw.fields,
                    &raw.clocks,
                    key_row.as_ref(),
                    self.sealer.as_ref(),
                )
                .map(|opened| opened.fields)
                .unwrap_or_else(|| raw.fields.clone());
                if self.fit_oversized_fields(kind, id, &base_plain, key_row.as_ref(), &mut set) {
                    sealed =
                        sealing::seal_set(kind, id, set, key_row.as_ref(), self.sealer.as_ref());
                }
            }
            self.held.remove(&row);
            if self.write_sealed_ops(kind, id, OpKind::Update, sealed.set) {
                written += 1;
            }
        }
        if written > 0 {
            tracing::info!(rows = written, "e2e: sealed values held for a key written");
        }
        written
    }

    /// Start this replica's clock at `ms` (see [`HlcClock::starting_at`]).
    #[cfg(test)]
    pub(crate) fn set_clock_for_tests(&mut self, ms: i64) {
        self.clock = self::core::HlcClock::starting_at(ms);
    }

    /// Whether any sealed value waits for a key.
    pub fn has_held(&self) -> bool {
        !self.held.is_empty()
    }

    /// The sealed fields of `kind/id` this device wrote but holds for want
    /// of a key (see [`Self::write_held`]).
    pub fn held_fields(&self, kind: &str, id: &str) -> Vec<String> {
        self.held
            .get(&(kind.to_string(), id.to_string()))
            .map(|fields| fields.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The sealed fields of `kind/id` this device can't open now: a read
    /// gives their stand-ins, so a read-modify-write of the row would
    /// replace the real values with them.
    pub fn sealed_unopened(&self, kind: &str, id: &str) -> Vec<String> {
        let Some(raw) = self.overlay_row_raw(kind, id) else {
            return Vec::new();
        };
        let key_row = self.key_row(kind, id, &raw.fields);
        sealing::open_row(
            kind,
            id,
            &raw.fields,
            &raw.clocks,
            key_row.as_ref(),
            self.sealer.as_ref(),
        )
        .map(|opened| opened.unopened)
        .unwrap_or_default()
    }

    /// Seal again the encrypted rows whose plain fields hold a newer write
    /// than their sealed ones (a shipped client's rename, §6.2). Any device
    /// holding the row's key may: the write is the value every current
    /// reader already shows. Returns how many rows were rewritten.
    pub fn reseal_due(&mut self) -> usize {
        let due: Vec<(String, String)> = std::mem::take(&mut *sealing::lock(&self.reseal))
            .into_iter()
            .collect();
        let mut written = 0;
        for (kind, id) in due {
            if self.reseal_row(&kind, &id) {
                written += 1;
            }
        }
        written
    }

    /// Seal whatever of `kind/id` an encrypted row holds in plaintext: a
    /// shipped client's write (§6.2), or every text field of a row whose
    /// chat or workspace was just switched (§9.3 step 4, §9.4 step 3).
    /// `true` when a sealed write was queued.
    pub fn reseal_row(&mut self, kind: &str, id: &str) -> bool {
        let Some(raw) = self.overlay_row_raw(kind, id) else {
            return false;
        };
        let key_row = self.key_row(kind, id, &raw.fields);
        let Some(opened) = sealing::open_row(
            kind,
            id,
            &raw.fields,
            &raw.clocks,
            key_row.as_ref(),
            self.sealer.as_ref(),
        ) else {
            return false;
        };
        let mut set: BTreeMap<String, Value> = opened
            .reseal
            .iter()
            .filter_map(|field| {
                opened
                    .fields
                    .get(field)
                    .map(|value| (field.clone(), value.clone()))
            })
            .collect();
        if set.is_empty() {
            return false;
        }
        let mut sealed = sealing::seal_set(
            kind,
            id,
            set.clone(),
            key_row.as_ref(),
            self.sealer.as_ref(),
        )
        .set;
        if self.has_oversized_sealed_group(kind, id, OpKind::Update, &sealed)
            && self.fit_oversized_fields(kind, id, &opened.fields, key_row.as_ref(), &mut set)
        {
            sealed = sealing::seal_set(kind, id, set, key_row.as_ref(), self.sealer.as_ref()).set;
        }
        if sealed.keys().any(|field| field.ends_with("Sealed")) {
            return self.write_sealed_ops(kind, id, OpKind::Update, sealed);
        }
        false
    }

    /// §9.3 step 4: switch a converting `chats`, `bots` or `memoryStores`
    /// row to `on` (`since` = `at`) and seal its own text fields with their
    /// stand-ins in the same op. Then every row its key seals (a chat's
    /// `sessions` row; a workspace's records) is rewritten sealed. `false`
    /// when the row doesn't exist or isn't being converted.
    pub fn switch_row_on(&mut self, kind: &str, id: &str, at: u64) -> Result<bool, DocError> {
        let Some(raw) = self.overlay_row_raw(kind, id) else {
            return Ok(false);
        };
        let Some(mut e2e) = sealing::parse_e2e(raw.fields.get("e2e")) else {
            return Ok(false);
        };
        if e2e.state == cypher_e2e::RowState::On {
            return Ok(true);
        }
        e2e.state = cypher_e2e::RowState::On;
        e2e.since = Some(at);
        let mut set: BTreeMap<String, Value> = BTreeMap::new();
        if let Some(rule) = cypher_e2e::fields::rule(kind) {
            for sealed in rule.sealed {
                if let Some(value) = raw.fields.get(sealed.field)
                    && !value.is_null()
                {
                    set.insert(sealed.field.to_string(), value.clone());
                }
            }
        }
        set.insert("e2e".into(), serde_json::to_value(&e2e)?);
        let sealed = self.seal_for_write(kind, id, set);
        self.write_sealed_ops(kind, id, OpKind::Update, sealed);
        for (dependent_kind, dependent_id) in self.rows_keyed_by(kind, id) {
            self.reseal_row(&dependent_kind, &dependent_id);
        }
        Ok(true)
    }

    /// The rows whose fields `kind/id`'s key seals, besides its own: the
    /// chat's `sessions` row, or every record naming the workspace.
    fn rows_keyed_by(&self, kind: &str, id: &str) -> Vec<(String, String)> {
        use cypher_e2e::fields::{KeyOf, SEALED_FIELDS};
        let mut out = Vec::new();
        for rule in SEALED_FIELDS {
            match (rule.key, kind) {
                (KeyOf::Chat, KIND_CHATS) => {
                    if self.overlay_row_raw(rule.kind, id).is_some() {
                        out.push((rule.kind.to_string(), id.to_string()));
                    }
                }
                (KeyOf::Bot, KIND_BOTS) => {
                    for row in self.overlay_rows_raw(rule.kind) {
                        if row.fields.get("botId").and_then(Value::as_str) == Some(id) {
                            out.push((rule.kind.to_string(), row.id));
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Every live row of `kind` as it travels.
    fn overlay_rows_raw(&self, kind: &str) -> Vec<RegistryRow> {
        let mut ids: Vec<String> = self
            .authoritative
            .get(kind)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for batch in &self.pending {
            for op in &batch.ops {
                if op.kind == kind && !ids.iter().any(|id| id == &op.id) {
                    ids.push(op.id.clone());
                }
            }
        }
        ids.iter()
            .filter_map(|id| self.overlay_row_raw(kind, id))
            .collect()
    }

    /// A cancelled conversion (§9.3 "Cancel"): drop the row's `e2e` field.
    /// Only before the switch: an `on` row is left alone. `false` when
    /// nothing was written.
    pub fn clear_row_e2e(&mut self, kind: &str, id: &str) -> Result<bool, DocError> {
        let Some(e2e) = self.row_e2e(kind, id) else {
            return Ok(false);
        };
        if e2e.state == cypher_e2e::RowState::On {
            return Ok(false);
        }
        self.write_raw(kind, id, OpKind::Update, fields([("e2e", Value::Null)]));
        Ok(true)
    }

    /// The `e2e` field of `kind/id` (`chats`, `bots`, `memoryStores`), if
    /// the row is encrypted (or being converted).
    pub fn row_e2e(&self, kind: &str, id: &str) -> Option<cypher_e2e::RowE2e> {
        let row = self.overlay_row_raw(kind, id)?;
        sealing::parse_e2e(row.fields.get("e2e"))
    }

    /// The live registry row that owns the synced doc `doc_id`, by the
    /// room-owner table (`cypher_proto::rooms::ROOM_OWNERS`): a chat's own
    /// `chats` row; a memory store's `memoryStores` row for the store's doc
    /// and for its archive's. Its kind and id; `None` when no live row owns
    /// it here.
    pub fn doc_owner(&self, doc_id: &str) -> Option<(&'static str, String)> {
        for owner in cypher_proto::rooms::ROOM_OWNERS {
            for rule in owner.docs {
                let Some(head) = doc_id.strip_suffix(rule.suffix) else {
                    continue;
                };
                if rule.apply(head) == doc_id && self.row_exists(owner.kind, head) {
                    return Some((owner.kind, head.to_string()));
                }
                // A row id the rule cut short: compare against every row.
                if rule
                    .max_chars
                    .is_some_and(|max| head.chars().count() == max)
                    && let Some(row) = self
                        .overlay_rows(owner.kind)
                        .into_iter()
                        .find(|row| rule.apply(&row.id) == doc_id)
                {
                    return Some((owner.kind, row.id));
                }
            }
        }
        None
    }

    /// Whether `chat_id`'s content lives in its `e2e1` room (§5.3).
    pub fn chat_encrypted(&self, chat_id: &str) -> bool {
        self.row_e2e(KIND_CHATS, chat_id)
            .is_some_and(|e2e| e2e.state == cypher_e2e::RowState::On)
    }

    /// Whether this device can both open and seal `kind/id` right now: `true`
    /// for a plaintext row, or when the installed sealer unwraps at least one
    /// read key and a write key for its `e2e` field.
    pub fn can_open_and_seal_row(&self, kind: &str, id: &str) -> bool {
        let Some(e2e) = self.row_e2e(kind, id) else {
            return true;
        };
        let Some(sealer) = self.sealer.as_ref() else {
            return false;
        };
        let keys = sealer.keys(kind, id, &e2e);
        !keys.read.is_empty() && keys.write.is_some()
    }

    /// Write the `e2e` field of a `chats`, `bots` or `memoryStores` row
    /// (only its host does, §3.4). `false` when the row doesn't exist.
    pub fn set_row_e2e(
        &mut self,
        kind: &str,
        id: &str,
        e2e: &cypher_e2e::RowE2e,
    ) -> Result<bool, DocError> {
        if self.overlay_row_raw(kind, id).is_none() {
            return Ok(false);
        }
        self.write_raw(
            kind,
            id,
            OpKind::Update,
            fields([("e2e", serde_json::to_value(e2e)?)]),
        );
        Ok(true)
    }

    /// The row as stored: authoritative + pending ops, sealed fields as
    /// they travel.
    fn overlay_row_raw(&self, kind: &str, id: &str) -> Option<RegistryRow> {
        self.overlay_row_stored(kind, id).filter(|r| !r.deleted)
    }

    /// [`Self::overlay_row_raw`] with its tombstone kept: `deleted` set when
    /// the last word on the row (authoritative, then this device's pending
    /// ops) is a delete.
    fn overlay_row_stored(&self, kind: &str, id: &str) -> Option<RegistryRow> {
        let mut row = self
            .authoritative
            .get(kind)
            .and_then(|m| m.get(id))
            .cloned();
        for batch in &self.pending {
            for op in &batch.ops {
                if op.kind == kind && op.id == id {
                    let (next, _) = apply_op(row.as_ref(), op);
                    if let Some(next) = next {
                        row = Some(next);
                    }
                }
            }
        }
        row
    }

    /// All live rows of `kind`, overlay applied.
    fn overlay_rows(&self, kind: &str) -> Vec<RegistryRow> {
        let mut ids: Vec<String> = self
            .authoritative
            .get(kind)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for batch in &self.pending {
            for op in &batch.ops {
                if op.kind == kind && !ids.iter().any(|id| id == &op.id) {
                    ids.push(op.id.clone());
                }
            }
        }
        ids.iter()
            .filter_map(|id| self.overlay_row(kind, id))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn overlay_rows_raw_for_tests(&self, kind: &str) -> Vec<RegistryRow> {
        let mut ids: Vec<String> = self
            .authoritative
            .get(kind)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for batch in &self.pending {
            for op in &batch.ops {
                if op.kind == kind && !ids.iter().any(|id| id == &op.id) {
                    ids.push(op.id.clone());
                }
            }
        }
        ids.iter()
            .filter_map(|id| self.overlay_row_raw(kind, id))
            .collect()
    }

    /// The raw row of `kind/id` as it travels (sealed fields sealed): the
    /// test and diagnostics surface for "what the Edge stores".
    pub fn raw_row(&self, kind: &str, id: &str) -> Option<RegistryRow> {
        self.overlay_row_raw(kind, id)
    }

    fn read_kind<T: serde::de::DeserializeOwned>(&self, kind: &str) -> Vec<T> {
        let mut out = Vec::new();
        for row in self.overlay_rows(kind) {
            let value = Value::Object(row.fields.clone().into_iter().collect());
            match serde_json::from_value::<T>(value) {
                Ok(parsed) => out.push(parsed),
                Err(err) => {
                    tracing::warn!(kind, row = %row.id, error = %err, "skipping malformed registry row");
                }
            }
        }
        out
    }

    fn row_exists(&self, kind: &str, id: &str) -> bool {
        self.overlay_row_raw(kind, id).is_some()
    }

    // ── typed API ───────────────────────────────────────────────────────────

    /// Upsert a full device row (writer discipline: callers pass their OWN device).
    pub fn upsert_device(&mut self, device: &Device) -> Result<(), DocError> {
        let set = fields([
            ("id", json!(device.id)),
            ("name", json!(device.name)),
            ("platform", json!(device.platform)),
            ("lastSeenAt", opt_ms(device.last_seen_at)),
            ("createdAt", opt_ms(device.created_at)),
            ("version", opt_str(device.version.as_deref())),
        ]);
        self.write(KIND_DEVICES, &device.id.clone(), OpKind::Upsert, set);
        Ok(())
    }

    /// LWW rename (settings UI; any device may write). `false` when no such row.
    /// The capabilities a device declares (`caps`, the registry hello's).
    pub fn set_device_caps(&mut self, device_id: &str, caps: &[&str]) -> Result<bool, DocError> {
        if !self.row_exists(KIND_DEVICES, device_id) {
            return Ok(false);
        }
        self.write(
            KIND_DEVICES,
            device_id,
            OpKind::Update,
            fields([("caps", json!(caps))]),
        );
        Ok(true)
    }

    pub fn rename_device(&mut self, device_id: &str, name: &str) -> Result<bool, DocError> {
        if !self.row_exists(KIND_DEVICES, device_id) {
            return Ok(false);
        }
        self.write(
            KIND_DEVICES,
            device_id,
            OpKind::Update,
            fields([("name", json!(name))]),
        );
        Ok(true)
    }

    /// Unpair a device: tombstone the device row only. Spaces and chats stay
    /// so the machine can keep its work after it drops to local-only.
    pub fn delete_device(&mut self, device_id: &str) -> Result<DeletedDevice, DocError> {
        let existed = self.row_exists(KIND_DEVICES, device_id);
        self.delete_row_ops(&[(KIND_DEVICES, device_id)]);
        Ok(DeletedDevice { existed })
    }

    /// Server's tombstone for this device (authoritative, ignoring overlay).
    /// Used to refuse a boot-time re-announce after another device unpaired us.
    pub fn device_is_tombstoned(&self, device_id: &str) -> bool {
        self.authoritative
            .get(KIND_DEVICES)
            .and_then(|m| m.get(device_id))
            .is_some_and(|row| row.deleted)
    }

    /// Drop unacked writes that would revive `device_id` (a pending upsert
    /// with a newer HLC would otherwise beat the tombstone on the next push).
    pub fn drop_pending_device_writes(&mut self, device_id: &str) {
        self.pending.retain_mut(|batch| {
            batch
                .ops
                .retain(|op| !(op.kind == KIND_DEVICES && op.id == device_id));
            !batch.ops.is_empty()
        });
    }

    /// Stamp `lastSeenAt` on an existing device row (boot/shutdown only —
    /// periodic liveness rides presence frames, never rows).
    pub fn set_device_last_seen(
        &mut self,
        device_id: &str,
        at: DateTime<Utc>,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_DEVICES, device_id) {
            return Ok(false);
        }
        self.write(
            KIND_DEVICES,
            device_id,
            OpKind::Update,
            fields([("lastSeenAt", json!(at.timestamp_millis()))]),
        );
        Ok(true)
    }

    pub fn read_devices(&self) -> Result<Vec<Device>, DocError> {
        let mut devices: Vec<Device> = self
            .read_kind::<rows::RawDevice>(KIND_DEVICES)
            .into_iter()
            .map(Device::from)
            .collect();
        devices.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(devices)
    }

    // ── spaces ──────────────────────────────────────────────────────────────

    pub fn upsert_space(&mut self, space: &Space) -> Result<(), DocError> {
        let set = fields([
            ("id", json!(space.id)),
            ("deviceId", json!(space.device_id)),
            ("path", json!(space.path)),
            ("name", opt_str(space.name.as_deref())),
            ("gitDetected", json!(space.git_detected)),
            ("gitCheckedAt", opt_ms(space.git_checked_at)),
            ("checkoutId", opt_str(space.checkout_id.as_deref())),
            ("createdAt", json!(space.created_at.timestamp_millis())),
            ("pinned", json!(space.pinned)),
            ("icon", opt_str(space.icon.as_deref())),
            ("color", opt_str(space.color.as_deref())),
        ]);
        self.write(KIND_SPACES, &space.id.clone(), OpKind::Upsert, set);
        Ok(())
    }

    pub fn space(&self, space_id: &str) -> Result<Option<Space>, DocError> {
        Ok(self
            .overlay_row(KIND_SPACES, space_id)
            .and_then(|row| row_to::<rows::RawSpace>(&row))
            .map(Space::from))
    }

    pub fn read_spaces(&self) -> Result<Vec<Space>, DocError> {
        let mut spaces: Vec<Space> = self
            .read_kind::<rows::RawSpace>(KIND_SPACES)
            .into_iter()
            .map(Space::from)
            .collect();
        spaces.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(spaces)
    }

    /// LWW display-name set from any device; `None` clears back to the derived
    /// name (basename of path). `false` when no such row.
    pub fn rename_space(&mut self, space_id: &str, name: Option<&str>) -> Result<bool, DocError> {
        if !self.row_exists(KIND_SPACES, space_id) {
            return Ok(false);
        }
        self.write(
            KIND_SPACES,
            space_id,
            OpKind::Update,
            fields([("name", opt_str(name))]),
        );
        Ok(true)
    }

    /// LWW user pin on a project row. `false` when no such row.
    pub fn set_space_pinned(&mut self, space_id: &str, pinned: bool) -> Result<bool, DocError> {
        if !self.row_exists(KIND_SPACES, space_id) {
            return Ok(false);
        }
        self.write(
            KIND_SPACES,
            space_id,
            OpKind::Update,
            fields([("pinned", json!(pinned))]),
        );
        Ok(true)
    }

    /// LWW sidebar glyph/colour keys on a project row (`None` clears to the
    /// default). `false` when no such row.
    pub fn set_space_appearance(
        &mut self,
        space_id: &str,
        icon: Option<&str>,
        color: Option<&str>,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_SPACES, space_id) {
            return Ok(false);
        }
        self.write(
            KIND_SPACES,
            space_id,
            OpKind::Update,
            fields([("icon", opt_str(icon)), ("color", opt_str(color))]),
        );
        Ok(true)
    }

    /// LWW user pin on a chat row. `false` when no such row.
    pub fn set_chat_pinned(&mut self, chat_id: &str, pinned: bool) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("pinned", json!(pinned))]),
        );
        Ok(true)
    }

    /// Owner-stamped git presence for the space folder (ownership is asserted
    /// by the engine layer, this is mechanism only).
    pub fn set_space_git(
        &mut self,
        space_id: &str,
        detected: bool,
        checkout_id: Option<&str>,
        checked_at: DateTime<Utc>,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_SPACES, space_id) {
            return Ok(false);
        }
        self.write(
            KIND_SPACES,
            space_id,
            OpKind::Update,
            fields([
                ("gitDetected", json!(detected)),
                ("checkoutId", opt_str(checkout_id)),
                ("gitCheckedAt", json!(checked_at.timestamp_millis())),
            ]),
        );
        Ok(true)
    }

    /// Hard-delete a space and cascade to its chats: one batch tombstones the
    /// space row and every chat/session row whose `spaceId` matches — the
    /// server applies the batch atomically. Returns the removed chat ids so
    /// the engine can drop local state.
    pub fn delete_space(&mut self, space_id: &str) -> Result<DeletedSpace, DocError> {
        let existed = self.row_exists(KIND_SPACES, space_id);
        let chat_ids: Vec<String> = self
            .read_chats()?
            .into_iter()
            .filter(|c| c.space_id.as_deref() == Some(space_id))
            .map(|c| c.id)
            .collect();
        let mut keys: Vec<(&str, &str)> = Vec::with_capacity(chat_ids.len() * 2 + 1);
        for chat_id in &chat_ids {
            keys.push((KIND_CHATS, chat_id));
            keys.push((KIND_SESSIONS, chat_id));
        }
        keys.push((KIND_SPACES, space_id));
        self.delete_row_ops(&keys);
        Ok(DeletedSpace { existed, chat_ids })
    }

    // ── chats ───────────────────────────────────────────────────────────────

    pub fn upsert_chat(&mut self, chat: &Chat) -> Result<(), DocError> {
        self.upsert_chat_with(chat, NewRow::default())
    }

    /// Whether a new chat comes from an encrypted chat or workspace: its
    /// parent, its workspace, the topic or store its memory pass writes, or
    /// `from` (a fork's or side chat's source).
    fn inherits_encryption(&self, chat: &Chat, from: Option<&str>) -> bool {
        let chat_on = |id: &str| self.chat_encrypted(id);
        let row_on = |kind: &str, id: &str| {
            self.row_e2e(kind, id)
                .is_some_and(|e2e| e2e.state == cypher_e2e::RowState::On)
        };
        from.is_some_and(chat_on)
            || chat
                .child
                .as_ref()
                .is_some_and(|child| chat_on(&child.parent_chat_id))
            // A workspace being converted already makes new topics,
            // threads and passes encrypted (§9.4 step 1).
            || chat
                .bot
                .as_ref()
                .is_some_and(|bot| self.row_e2e(KIND_BOTS, &bot.bot_id).is_some())
            || chat.memory.as_ref().is_some_and(|memory| {
                memory.topic.as_deref().is_some_and(chat_on)
                    || row_on(cypher_proto::KIND_MEMORY_STORES, &memory.store_id)
                    || matches!(&memory.scope,
                        cypher_proto::MemoryScope::Workspace { bot_id } if row_on(KIND_BOTS, bot_id))
            })
    }

    /// `chat` belongs to a workspace whose `bots` row exists and has no
    /// `e2e` field. (A workspace's first chat is written before its `bots`
    /// row; it follows the account's default, as the `bots` row then does.)
    fn in_plaintext_workspace(&self, chat: &Chat) -> bool {
        chat.bot.as_ref().is_some_and(|marker| {
            self.overlay_row_raw(KIND_BOTS, &marker.bot_id).is_some()
                && self.row_e2e(KIND_BOTS, &marker.bot_id).is_none()
        })
    }

    /// [`Self::upsert_chat`] of a chat that may be new: a new row this
    /// device writes gets its `e2e` field from the sealer (inherited from
    /// where it comes from, or the account's default), in the same op as
    /// its fields, so nothing of it is ever written in plaintext.
    pub fn upsert_chat_with(&mut self, chat: &Chat, new: NewRow<'_>) -> Result<(), DocError> {
        let e2e = match (&self.sealer, self.overlay_row_raw(KIND_CHATS, &chat.id)) {
            (Some(sealer), None) => {
                let inherited = self.inherits_encryption(chat, new.from);
                // A workspace converts as a unit (§9.4): a plaintext
                // workspace's new topics, threads and passes stay plaintext
                // whatever the account's default, until "Encrypt this
                // workspace" (an encrypted topic of a plaintext workspace
                // would leave the workspace with no way to be encrypted).
                let requested = new
                    .encrypted
                    .or_else(|| self.in_plaintext_workspace(chat).then_some(false));
                sealer.new_row(KIND_CHATS, &chat.id, inherited, requested)
            }
            _ => None,
        };
        let config = match &chat.config {
            Some(config) => serde_json::to_value(config)?,
            None => Value::Null,
        };
        let set = fields([
            ("id", json!(chat.id)),
            ("deviceId", json!(chat.device_id)),
            ("title", opt_str(chat.title.as_deref())),
            ("archived", json!(chat.archived)),
            ("pinned", json!(chat.pinned)),
            ("cwd", opt_str(chat.cwd.as_deref())),
            ("branch", opt_str(chat.branch.as_deref())),
            ("checkoutId", opt_str(chat.checkout_id.as_deref())),
            ("config", config),
            (
                "lastMessagePreview",
                opt_str(chat.last_message_preview.as_deref()),
            ),
            ("lastMessageAt", opt_ms(chat.last_message_at)),
            ("createdAt", json!(chat.created_at.timestamp_millis())),
            (
                "harnessSessionId",
                opt_str(chat.harness_session_id.as_deref()),
            ),
            (
                "harnessSessionCwd",
                opt_str(chat.harness_session_cwd.as_deref()),
            ),
            ("spaceId", opt_str(chat.space_id.as_deref())),
            ("lastSeenAt", opt_ms(chat.last_seen_at)),
            (
                "roomGen",
                chat.room_gen.map(|g| json!(g)).unwrap_or(Value::Null),
            ),
            (
                "child",
                chat.child
                    .as_ref()
                    .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
                    .unwrap_or(Value::Null),
            ),
            (
                "bot",
                chat.bot
                    .as_ref()
                    .map(|b| serde_json::to_value(b).unwrap_or(Value::Null))
                    .unwrap_or(Value::Null),
            ),
            (
                "memory",
                chat.memory
                    .as_ref()
                    .map(|m| serde_json::to_value(m).unwrap_or(Value::Null))
                    .unwrap_or(Value::Null),
            ),
        ]);
        let mut set = set;
        // Written only when set: an upsert from a device that never read the
        // field must not clear what the workspace's host stamped.
        if let Some(by) = &chat.started_by {
            set.insert("startedBy".into(), serde_json::to_value(by)?);
        }
        if let Some(runtime) = &chat.runtime {
            set.insert("runtime".into(), json!(runtime));
        }
        if let Some(e2e) = e2e {
            set.insert("e2e".into(), serde_json::to_value(e2e)?);
        }
        self.write(KIND_CHATS, &chat.id.clone(), OpKind::Upsert, set);
        Ok(())
    }

    /// The owner's "Encrypt this chat" request (`encryptRequestedAt`,
    /// docs/design/e2e-chats.md §9.3), or its cancellation (`None`).
    pub fn set_chat_encrypt_requested(
        &mut self,
        chat_id: &str,
        at: Option<i64>,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([(
                "encryptRequestedAt",
                at.map(|at| json!(at)).unwrap_or(Value::Null),
            )]),
        );
        Ok(true)
    }

    /// Mark the runtime a chat runs on ([`Chat::runtime`]).
    pub fn set_chat_runtime(&mut self, chat_id: &str, runtime: &str) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("runtime", json!(runtime))]),
        );
        Ok(true)
    }

    /// Mark a session as started by a workspace ([`Chat::started_by`]).
    pub fn set_chat_started_by(
        &mut self,
        chat_id: &str,
        by: &cypher_proto::ChatStartedBy,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("startedBy", serde_json::to_value(by)?)]),
        );
        Ok(true)
    }

    /// Claim-on-first-command row: ONLY the fields the claim actually knows
    /// (identity, cwd, space). Absent fields carry no clocked write, so the
    /// real `createChat` upsert — racing behind on the registry channel with
    /// older clocks — still lands its `config`/`title` under per-field LWW
    /// instead of losing them to `Null` deletes.
    pub fn claim_chat(
        &mut self,
        chat_id: &str,
        cwd: Option<&str>,
        space_id: Option<&str>,
        created_at: DateTime<Utc>,
    ) {
        let mut set = fields([
            ("id", json!(chat_id)),
            ("deviceId", json!(self.device_id())),
            ("createdAt", json!(created_at.timestamp_millis())),
        ]);
        if let Some(cwd) = cwd {
            set.insert("cwd".into(), json!(cwd));
        }
        if let Some(space_id) = space_id {
            set.insert("spaceId".into(), json!(space_id));
        }
        self.write(KIND_CHATS, chat_id, OpKind::Upsert, set);
    }

    /// Synced seen marker (LWW) with a monotonic guard: no write when the
    /// stored stamp is already >= `at`.
    pub fn set_chat_seen(&mut self, chat_id: &str, at: DateTime<Utc>) -> Result<bool, DocError> {
        let Some(row) = self.overlay_row(KIND_CHATS, chat_id) else {
            return Ok(false);
        };
        let current = row.fields.get("lastSeenAt").and_then(Value::as_i64);
        if current.is_some_and(|ms| ms >= at.timestamp_millis()) {
            return Ok(true);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("lastSeenAt", json!(at.timestamp_millis()))]),
        );
        Ok(true)
    }

    pub fn chat(&self, chat_id: &str) -> Result<Option<Chat>, DocError> {
        Ok(self
            .overlay_row(KIND_CHATS, chat_id)
            .and_then(|row| row_to::<rows::RawChat>(&row))
            .map(Chat::from))
    }

    pub fn read_chats(&self) -> Result<Vec<Chat>, DocError> {
        let mut chats: Vec<Chat> = self
            .read_kind::<rows::RawChat>(KIND_CHATS)
            .into_iter()
            .map(Chat::from)
            .collect();
        chats.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(chats)
    }

    pub fn rename_chat(&mut self, chat_id: &str, title: &str) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("title", json!(title))]),
        );
        Ok(true)
    }

    pub fn set_chat_archived(&mut self, chat_id: &str, archived: bool) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("archived", json!(archived))]),
        );
        Ok(true)
    }

    pub fn set_chat_branch(&mut self, chat_id: &str, branch: &str) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("branch", json!(branch))]),
        );
        Ok(true)
    }

    /// Session migration: move the chat to another project, and possibly
    /// another host device, in ONE write. Every field naming where the chat
    /// runs changes together, so no reader sees the new host with the old
    /// folder or session. Title, config, pins and activity are untouched
    /// (per-field LWW). `branch` and `checkoutId` clear: the new host's diff
    /// reconciler stamps the destination checkout.
    pub fn rehome_chat(&mut self, chat_id: &str, home: &ChatHome) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([
                ("deviceId", json!(home.device_id)),
                ("spaceId", json!(home.space_id)),
                ("cwd", json!(home.cwd)),
                ("branch", Value::Null),
                ("checkoutId", Value::Null),
                ("harnessSessionId", json!(home.harness_session_id)),
                ("harnessSessionCwd", json!(home.harness_session_cwd)),
            ]),
        );
        Ok(true)
    }

    /// Retarget the chat onto another folder — the mid-session "switch to an
    /// existing worktree" move. Harness resume is cwd-scoped, so the next run
    /// in the new folder starts a fresh harness conversation by design.
    pub fn set_chat_cwd(&mut self, chat_id: &str, cwd: &str) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("cwd", json!(cwd))]),
        );
        Ok(true)
    }

    pub fn set_chat_checkout(
        &mut self,
        chat_id: &str,
        checkout_id: &str,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("checkoutId", json!(checkout_id))]),
        );
        Ok(true)
    }

    pub fn set_chat_config(
        &mut self,
        chat_id: &str,
        config: &ChatConfig,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        let value = serde_json::to_value(config)?;
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("config", value)]),
        );
        Ok(true)
    }

    /// Host-side resume continuity. An empty `session_id` is the explicit
    /// "do not resume" tombstone written after a harness rejects a resume.
    pub fn set_chat_harness_session(
        &mut self,
        chat_id: &str,
        session_id: &str,
        cwd: &str,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([
                ("harnessSessionId", json!(session_id)),
                ("harnessSessionCwd", json!(cwd)),
            ]),
        );
        Ok(true)
    }

    /// Host-side activity bump WITHOUT a new preview: the run now needs the
    /// user (a question, an error) though no message text was written. Moving
    /// `lastMessageAt` past the synced seen marker makes the chat unseen on
    /// every device, so opening it anywhere reads it everywhere.
    pub fn touch_chat_activity(
        &mut self,
        chat_id: &str,
        at: DateTime<Utc>,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("lastMessageAt", json!(at.timestamp_millis()))]),
        );
        Ok(true)
    }

    /// Host-side sidebar freshness: preview + timestamp of the latest message.
    pub fn set_chat_last_message(
        &mut self,
        chat_id: &str,
        preview: &str,
        at: DateTime<Utc>,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([
                ("lastMessagePreview", json!(preview)),
                ("lastMessageAt", json!(at.timestamp_millis())),
            ]),
        );
        Ok(true)
    }

    /// Whether `chat_id`'s row is known to be deleted: its tombstone, from
    /// the server or this device's own pending delete. A chat this replica
    /// never saw, or one that is live, is not (a tombstone the server has
    /// since collected is forgotten with it).
    pub fn chat_is_tombstoned(&self, chat_id: &str) -> bool {
        self.overlay_row_stored(KIND_CHATS, chat_id)
            .is_some_and(|row| row.deleted)
    }

    /// Tombstone: delete the chat row (and its session-status row). The
    /// per-chat session doc remains — this removes the index entry only.
    pub fn delete_chat(&mut self, chat_id: &str) -> Result<bool, DocError> {
        let existed = self.row_exists(KIND_CHATS, chat_id);
        self.delete_row_ops(&[(KIND_CHATS, chat_id), (KIND_SESSIONS, chat_id)]);
        Ok(existed)
    }

    /// Tombstone `chat_id` and every chat below it
    /// ([`cypher_proto::chat_tree::chat_and_descendants`]), with their
    /// session rows, in one batch: no device ever sees a live child under a
    /// deleted parent, and an engine that stops halfway leaves none. The
    /// ids, the deleted chat first.
    pub fn delete_chat_tree(&mut self, chat_id: &str) -> Result<Vec<String>, DocError> {
        let chats = self.read_chats()?;
        let ids = cypher_proto::chat_tree::chat_and_descendants(
            chat_id,
            chats.iter().map(|c| (c.id.as_str(), c.parent_chat_id())),
        );
        let keys: Vec<(&str, &str)> = ids
            .iter()
            .flat_map(|id| [(KIND_CHATS, id.as_str()), (KIND_SESSIONS, id.as_str())])
            .collect();
        self.delete_row_ops(&keys);
        Ok(ids)
    }

    // ── sessions ────────────────────────────────────────────────────────────

    /// Upsert a session-status row (writer discipline: each device writes only
    /// its own runs' rows). Staleness is checked client-side via `updatedAt`.
    /// The live `subagents` projection rides the same row: non-empty → the
    /// JSON array field, empty → a Null delete (a settled snapshot clears the
    /// column). The context gauge rides it too, but is only ever replaced: a
    /// row with no reading (a fresh process that hasn't measured yet) leaves
    /// the stored one in place rather than blanking other devices' rings.
    /// Throughput is the opposite: it belongs to one turn, so a row without
    /// it (settled, or a new turn before its first reading) clears it. So
    /// does a context recovery: a row without one ends it, and a turn's
    /// narrated progress.
    pub fn upsert_session(&mut self, session: &Session) -> Result<(), DocError> {
        self.write_session(session, &session.subagents)
    }

    /// [`Self::upsert_session`] with the `subagents` projection given. The
    /// harness lets it grow to 32 runs of 4 KiB each; the row is one op the
    /// Edge caps at 16 Ki, so a session with many subagents wrote rows the
    /// Edge refused, and its status reached no other device until the list
    /// shrank. A row that would be over the cap carries a shortened list
    /// ([`fit_subagents`]); this device's own view is not the row and keeps
    /// every run.
    fn write_session(&mut self, session: &Session, runs: &[SubagentRun]) -> Result<(), DocError> {
        let subagents = serde_json::to_value(runs)?;
        let mut set = fields([
            ("chatId", json!(session.chat_id)),
            ("deviceId", json!(session.device_id)),
            ("status", serde_json::to_value(session.status)?),
            ("startedAt", opt_ms(session.started_at)),
            ("updatedAt", json!(session.updated_at.timestamp_millis())),
            (
                "subagents",
                if runs.is_empty() {
                    Value::Null
                } else {
                    subagents
                },
            ),
            (
                "throughput",
                match session.throughput {
                    Some(throughput) => serde_json::to_value(throughput)?,
                    None => Value::Null,
                },
            ),
            (
                "recovery",
                match &session.recovery {
                    Some(recovery) => serde_json::to_value(recovery)?,
                    None => Value::Null,
                },
            ),
            (
                "progress",
                match &session.progress {
                    Some(progress) => serde_json::to_value(progress)?,
                    None => Value::Null,
                },
            ),
            (
                "notice",
                match &session.notice {
                    Some(notice) => serde_json::to_value(notice)?,
                    None => Value::Null,
                },
            ),
            (
                "asking",
                match &session.asking {
                    Some(asking) => serde_json::to_value(asking)?,
                    None => Value::Null,
                },
            ),
        ]);
        if let Some(usage) = session.context_usage {
            set.insert("contextUsage".into(), serde_json::to_value(usage)?);
        }
        // Measured as it travels: sealed fields take about 4/3 of their
        // plaintext plus a stand-in (§4.8), so shrinking the plain list by
        // the excess always shrinks the sealed row by at least as much.
        let set = self.seal_for_write(KIND_SESSIONS, &session.chat_id, set);
        let units = json_units(&set)?;
        if units > RECORD_MAX_BYTES && !runs.is_empty() {
            // What the row has left for the list once everything else is in.
            let list = json_units(&runs)?;
            let room = RECORD_MAX_BYTES.saturating_sub(units - list);
            let fitted = fit_subagents(runs, room);
            if fitted != runs {
                return self.write_session(session, &fitted);
            }
        }
        self.write_raw(KIND_SESSIONS, &session.chat_id.clone(), OpKind::Upsert, set);
        Ok(())
    }

    pub fn read_sessions(&self) -> Result<Vec<Session>, DocError> {
        let mut sessions: Vec<Session> = self
            .read_kind::<rows::RawSession>(KIND_SESSIONS)
            .into_iter()
            .map(Session::from)
            .collect();
        sessions.sort_by(|a, b| a.chat_id.cmp(&b.chat_id));
        Ok(sessions)
    }

    // ── bots ────────────────────────────────────────────────────────────────

    /// Upsert a full bot row (creation, on the bot's host device).
    pub fn upsert_bot(&mut self, bot: &Bot) -> Result<(), DocError> {
        let set = fields([
            ("id", json!(bot.id)),
            ("name", json!(bot.name)),
            ("icon", opt_str(bot.icon.as_deref())),
            ("color", opt_str(bot.color.as_deref())),
            ("hostDeviceId", json!(bot.host_device_id)),
            ("chatId", json!(bot.chat_id)),
            ("instructions", opt_str(bot.instructions.as_deref())),
            ("scope", serde_json::to_value(&bot.scope)?),
            ("capabilities", serde_json::to_value(bot.capabilities)?),
            ("paused", json!(bot.paused)),
            ("createdAt", json!(bot.created_at.timestamp_millis())),
            ("plans", serde_json::to_value(bot.plans)?),
            ("sessionChoice", serde_json::to_value(&bot.session_choice)?),
        ]);
        let mut set = set;
        if !bot.topics.is_default() {
            set.insert("topics".into(), serde_json::to_value(bot.topics)?);
        }
        if let Some(room_id) = &bot.bot_room_id {
            set.insert("botRoomId".into(), json!(room_id));
        }
        if let Some(migrated_at) = bot.migrated_at {
            set.insert("migratedAt".into(), json!(migrated_at));
        }
        if let (Some(sealer), None) = (&self.sealer, self.overlay_row_raw(KIND_BOTS, &bot.id))
            && let Some(e2e) = sealer.new_row(KIND_BOTS, &bot.id, false, None)
        {
            set.insert("e2e".into(), serde_json::to_value(e2e)?);
        }
        let sealed = self.seal_for_write(KIND_BOTS, &bot.id, set);
        self.write_checked_split(KIND_BOTS, &bot.id, OpKind::Upsert, sealed)?;
        Ok(())
    }

    /// A chat's bot marker, rewritten by the workspace's host (a topic's
    /// marker becomes `thread: segment` when it closes, and back to `main`
    /// when a migration is undone). `false` when no such row.
    pub fn set_chat_bot_marker(
        &mut self,
        chat_id: &str,
        marker: &cypher_proto::BotChat,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_CHATS, chat_id) {
            return Ok(false);
        }
        self.write(
            KIND_CHATS,
            chat_id,
            OpKind::Update,
            fields([("bot", serde_json::to_value(marker)?)]),
        );
        Ok(true)
    }

    /// Move the workspace's chat to its current topic
    /// (docs/design/workspace-segments.md §3.4). The host's alone: no client
    /// operation writes `chatId`. `false` when no such row.
    pub fn set_bot_chat_id(&mut self, bot_id: &str, chat_id: &str) -> Result<bool, DocError> {
        if !self.row_exists(KIND_BOTS, bot_id) {
            return Ok(false);
        }
        self.write(
            KIND_BOTS,
            bot_id,
            OpKind::Update,
            fields([("chatId", json!(chat_id))]),
        );
        Ok(true)
    }

    /// Record the synced Edge `BotRoom` id on `bot_id` (host backfill so a
    /// future destination host can take over the room). `false` when no such row.
    pub fn set_bot_room_id(&mut self, bot_id: &str, room_id: &str) -> Result<bool, DocError> {
        if !self.row_exists(KIND_BOTS, bot_id) {
            return Ok(false);
        }
        self.write(
            KIND_BOTS,
            bot_id,
            OpKind::Update,
            fields([("botRoomId", json!(room_id))]),
        );
        Ok(true)
    }

    /// Transfer a workspace (`bots` row) to a new host device and topic chat
    /// atomically inside a batch. Keeps `BotUpdate` free of `host_device_id`
    /// so normal LWW edits cannot bypass migration. `false` when no such row.
    pub fn transfer_bot_host(
        &mut self,
        bot_id: &str,
        host_device_id: &str,
        chat_id: &str,
        migrated_at: i64,
        bot_room_id: Option<&str>,
        scope: Option<&cypher_proto::BotScope>,
    ) -> Result<bool, DocError> {
        if !self.row_exists(KIND_BOTS, bot_id) {
            return Ok(false);
        }
        let mut set = fields([
            ("hostDeviceId", json!(host_device_id)),
            ("chatId", json!(chat_id)),
            ("migratedAt", json!(migrated_at)),
        ]);
        if let Some(room_id) = bot_room_id {
            set.insert("botRoomId".into(), json!(room_id));
        }
        if let Some(scope) = scope {
            set.insert("scope".into(), serde_json::to_value(scope)?);
        }
        self.write(KIND_BOTS, bot_id, OpKind::Update, set);
        Ok(true)
    }

    /// Transfer a `memoryStores` row's `hostDeviceId` when present (so E2E
    /// rekey and stub posting follow the workspace to its new host). `false`
    /// when the store row does not exist yet.
    pub fn set_memory_store_host(
        &mut self,
        store_id: &str,
        host_device_id: &str,
    ) -> Result<bool, DocError> {
        if !self.row_exists(cypher_proto::KIND_MEMORY_STORES, store_id) {
            return Ok(false);
        }
        self.write(
            cypher_proto::KIND_MEMORY_STORES,
            store_id,
            OpKind::Update,
            fields([("hostDeviceId", json!(host_device_id))]),
        );
        Ok(true)
    }

    /// LWW edit from any device: each `Some` field is written, `None` fields
    /// are left alone. `false` when no such row.
    pub fn update_bot(&mut self, bot_id: &str, update: &BotUpdate) -> Result<bool, DocError> {
        if !self.row_exists(KIND_BOTS, bot_id) {
            return Ok(false);
        }
        let mut set = BTreeMap::new();
        if let Some(name) = &update.name {
            set.insert("name".into(), json!(name));
        }
        if let Some(icon) = &update.icon {
            set.insert("icon".into(), opt_str(icon.as_deref()));
        }
        if let Some(color) = &update.color {
            set.insert("color".into(), opt_str(color.as_deref()));
        }
        if let Some(instructions) = &update.instructions {
            set.insert("instructions".into(), opt_str(instructions.as_deref()));
        }
        if let Some(scope) = &update.scope {
            set.insert("scope".into(), serde_json::to_value(scope)?);
        }
        if let Some(capabilities) = &update.capabilities {
            set.insert("capabilities".into(), serde_json::to_value(capabilities)?);
        }
        if let Some(paused) = update.paused {
            set.insert("paused".into(), json!(paused));
        }
        if let Some(plans) = &update.plans {
            set.insert("plans".into(), serde_json::to_value(plans)?);
        }
        if let Some(choice) = &update.session_choice {
            set.insert("sessionChoice".into(), serde_json::to_value(choice)?);
        }
        if let Some(topics) = &update.topics {
            set.insert("topics".into(), serde_json::to_value(topics)?);
        }
        if set.is_empty() {
            return Ok(true);
        }
        let sealed = self.seal_for_write(KIND_BOTS, bot_id, set);
        self.write_checked_split(KIND_BOTS, bot_id, OpKind::Update, sealed)?;
        Ok(true)
    }

    pub fn bot(&self, bot_id: &str) -> Result<Option<Bot>, DocError> {
        Ok(self
            .overlay_row(KIND_BOTS, bot_id)
            .and_then(|row| row_to::<rows::RawBot>(&row))
            .map(Bot::from))
    }

    pub fn read_bots(&self) -> Result<Vec<Bot>, DocError> {
        let mut bots: Vec<Bot> = self
            .read_kind::<rows::RawBot>(KIND_BOTS)
            .into_iter()
            .map(Bot::from)
            .collect();
        bots.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        Ok(bots)
    }

    /// Tombstone the bot with every chat it owns (its bot chat and hidden
    /// threads) and their status rows, and its records, in one batch.
    /// Connections and invites stay: the bot's host revokes them on the Edge
    /// first. Returns the bot's chat ids (its bot chat first) when the bot
    /// existed.
    pub fn delete_bot(&mut self, bot_id: &str) -> Result<Option<Vec<String>>, DocError> {
        let Some(bot) = self.bot(bot_id)? else {
            return Ok(None);
        };
        let mut chat_ids = vec![bot.chat_id.clone()];
        chat_ids.extend(
            self.read_chats()?
                .into_iter()
                .filter(|c| c.id != bot.chat_id)
                .filter(|c| c.bot.as_ref().is_some_and(|m| m.bot_id == bot_id))
                .map(|c| c.id),
        );
        let records = self.read_bot_records();
        let mut records_of: Vec<(&str, String)> = Vec::new();
        use cypher_proto as p;
        records_of.extend(
            records
                .work
                .iter()
                .filter(|r| r.bot_id == bot_id)
                .map(|r| (p::KIND_BOT_WORK, r.id.clone())),
        );
        records_of.extend(
            records
                .notes
                .iter()
                .filter(|r| r.bot_id == bot_id)
                .map(|r| (p::KIND_BOT_NOTES, r.id.clone())),
        );
        // The workspace's memory row goes with it (its doc stays unread).
        records_of.extend(
            records
                .memory_stores
                .iter()
                .filter(
                    |r| matches!(&r.scope, p::MemoryScope::Workspace { bot_id: b } if b == bot_id),
                )
                .map(|r| (p::KIND_MEMORY_STORES, r.id.clone())),
        );
        records_of.extend(
            records
                .routines
                .iter()
                .filter(|r| r.bot_id == bot_id)
                .map(|r| (p::KIND_BOT_ROUTINES, r.id.clone())),
        );
        records_of.extend(
            records
                .shortcuts
                .iter()
                .filter(|r| r.bot_id == bot_id)
                .map(|r| (p::KIND_BOT_SHORTCUTS, r.id.clone())),
        );
        records_of.extend(
            records
                .activity
                .iter()
                .filter(|r| r.bot_id == bot_id)
                .map(|r| (p::KIND_BOT_ACTIVITY, r.id.clone())),
        );
        records_of.extend(
            records
                .approvals
                .iter()
                .filter(|r| r.bot_id == bot_id)
                .map(|r| (p::KIND_BOT_APPROVALS, r.id.clone())),
        );
        records_of.extend(
            records
                .exchanges
                .iter()
                .filter(|r| r.bot_id == bot_id)
                .map(|r| (p::KIND_BOT_EXCHANGES, r.id.clone())),
        );
        // Its chat's topics and its owner's decisions
        // (docs/design/workspace-segments.md §4.1); the topics' chats are
        // marked with the bot and went above.
        records_of.extend(
            records
                .segments
                .iter()
                .filter(|r| r.bot_id == bot_id)
                .map(|r| (p::KIND_BOT_SEGMENTS, r.id.clone())),
        );
        records_of.extend(
            records
                .decisions
                .iter()
                .filter(|r| r.bot_id == bot_id)
                .map(|r| (p::KIND_BOT_DECISIONS, r.id.clone())),
        );
        // The sessions its plans started are ordinary sessions and stay.
        // With their workspace gone nothing would list them, so they go
        // back to being the owner's own.
        let started: Vec<String> = self
            .read_chats()?
            .into_iter()
            .filter(|c| c.started_by.as_ref().is_some_and(|by| by.bot_id == bot_id))
            .map(|c| c.id)
            .collect();
        for chat_id in &started {
            self.write(
                KIND_CHATS,
                chat_id,
                OpKind::Update,
                fields([("startedBy", Value::Null)]),
            );
        }
        let mut keys: Vec<(&str, &str)> = vec![(KIND_BOTS, bot_id)];
        for chat_id in &chat_ids {
            keys.push((KIND_CHATS, chat_id));
            keys.push((KIND_SESSIONS, chat_id));
        }
        keys.extend(records_of.iter().map(|(kind, id)| (*kind, id.as_str())));
        self.delete_row_ops(&keys);
        Ok(Some(chat_ids))
    }

    // ── bot records (cypher_proto::bot_records) ─────────────────────────────

    /// Write `fields` of a record row, creating it when missing. Each field
    /// is its own LWW value, so a writer sends only the fields it owns.
    /// Refuses a write the Edge would refuse (over [`RECORD_MAX_BYTES`]):
    /// a refused batch would wedge sync for every later write.
    pub fn put_record(
        &mut self,
        kind: &str,
        id: &str,
        fields: serde_json::Map<String, Value>,
    ) -> Result<(), DocError> {
        if fields.is_empty() {
            return Ok(());
        }
        let set = self.seal_for_write(kind, id, fields.into_iter().collect());
        check_record(kind, id, &set)?;
        self.write_raw(kind, id, OpKind::Upsert, set);
        Ok(())
    }

    /// Write `fields` of an existing record; `false` when there is none.
    pub fn update_record(
        &mut self,
        kind: &str,
        id: &str,
        fields: serde_json::Map<String, Value>,
    ) -> Result<bool, DocError> {
        if !self.row_exists(kind, id) {
            return Ok(false);
        }
        if !fields.is_empty() {
            let set = self.seal_for_write(kind, id, fields.into_iter().collect());
            check_record(kind, id, &set)?;
            self.write_raw(kind, id, OpKind::Update, set);
        }
        Ok(true)
    }

    /// Tombstone records, in batches the Edge accepts.
    pub fn delete_records(&mut self, kind: &str, ids: &[String]) {
        let keys: Vec<(&str, &str)> = ids.iter().map(|id| (kind, id.as_str())).collect();
        self.delete_row_ops(&keys);
    }

    /// One record's fields, overlay applied.
    pub fn record(&self, kind: &str, id: &str) -> Option<Value> {
        self.overlay_row(kind, id)
            .map(|row| Value::Object(row.fields.into_iter().collect()))
    }

    /// Every live record of `kind` decoded as `T`; malformed rows are
    /// skipped with a warning.
    pub fn read_records<T: serde::de::DeserializeOwned>(&self, kind: &str) -> Vec<T> {
        self.read_kind(kind)
    }

    /// Every bot record.
    pub fn read_bot_records(&self) -> cypher_proto::BotRecords {
        use cypher_proto as p;
        let mut records = p::BotRecords {
            work: self.read_records(p::KIND_BOT_WORK),
            notes: self.read_records(p::KIND_BOT_NOTES),
            routines: self.read_records(p::KIND_BOT_ROUTINES),
            activity: self.read_records(p::KIND_BOT_ACTIVITY),
            approvals: self.read_records(p::KIND_BOT_APPROVALS),
            connections: self.read_records(p::KIND_BOT_CONNECTIONS),
            invites: self.read_records(p::KIND_BOT_INVITES),
            exchanges: self.read_records(p::KIND_BOT_EXCHANGES),
            memory_stores: self.read_records(p::KIND_MEMORY_STORES),
            shortcuts: self.read_records(p::KIND_BOT_SHORTCUTS),
            segments: self.read_records(p::KIND_BOT_SEGMENTS),
            decisions: self.read_records(p::KIND_BOT_DECISIONS),
        };
        records.memory_stores.sort_by(|a, b| a.id.cmp(&b.id));
        // Stable orders: newest first for logs, oldest first for the rest.
        records
            .work
            .sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        records
            .notes
            .sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        records
            .routines
            .sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        records
            .activity
            .sort_by(|a, b| b.at.cmp(&a.at).then(b.id.cmp(&a.id)));
        records
            .approvals
            .sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        records
            .connections
            .sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        records
            .invites
            .sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        records
            .exchanges
            .sort_by(|a, b| b.asked_at.cmp(&a.asked_at).then(a.id.cmp(&b.id)));
        records.segments.sort_by(|a, b| {
            a.bot_id
                .cmp(&b.bot_id)
                .then(a.seq.cmp(&b.seq))
                .then(a.id.cmp(&b.id))
        });
        records
            .decisions
            .sort_by(|a, b| b.at.cmp(&a.at).then(a.id.cmp(&b.id)));
        records
    }

    // ── whole-doc read ──────────────────────────────────────────────────────

    pub fn read_all(&self) -> Result<WorkspaceState, DocError> {
        Ok(WorkspaceState {
            devices: self.read_devices()?,
            spaces: self.read_spaces()?,
            chats: self.read_chats()?,
            sessions: self.read_sessions()?,
            bots: self.read_bots()?,
        })
    }
}

// ── size caps ───────────────────────────────────────────────────────────────

/// The Edge's per-op cap (`MAX_OP_BYTES` in `apps/edge/src/registry/
/// registry-core.ts`), which it measures as `JSON.stringify(op).length`:
/// UTF-16 code units.
pub const EDGE_OP_MAX_UNITS: usize = 16 * 1024;

/// `value`'s JSON length as the Edge measures it.
fn json_units<T: Serialize + ?Sized>(value: &T) -> Result<usize, DocError> {
    Ok(serde_json::to_string(value)?.encode_utf16().count())
}

/// An op's size on the wire, as the Edge measures it. An op that won't
/// serialize counts as over any cap.
fn op_units(op: &RowOp) -> usize {
    json_units(op).unwrap_or(usize::MAX)
}

/// A settled run's task, and any run's once the list is still too long.
const SUBAGENT_TASK_SHORT: usize = 120;
/// The one line of progress kept beside it.
const SUBAGENT_PROGRESS_SHORT: usize = 160;

/// `runs` shortened until their JSON fits `room` UTF-16 units, giving up
/// what other devices need least first: settled runs keep a short task and
/// the last line of their progress, then running ones do too, then whole
/// runs go, the ones that settled longest ago first and the longest-running
/// last. The order of what stays is kept.
fn fit_subagents(runs: &[SubagentRun], room: usize) -> Vec<SubagentRun> {
    let fits = |runs: &[SubagentRun]| json_units(runs).is_ok_and(|units| units <= room);
    let mut runs = runs.to_vec();
    if fits(&runs) {
        return runs;
    }
    let settled = |run: &SubagentRun| run.status != SubagentRunStatus::Running;
    let shorten = |run: &mut SubagentRun| {
        run.task = short(&run.task, SUBAGENT_TASK_SHORT);
        run.progress = run
            .progress
            .as_deref()
            .and_then(|progress| progress.lines().rev().find(|line| !line.trim().is_empty()))
            .map(|line| short(line, SUBAGENT_PROGRESS_SHORT));
    };
    runs.iter_mut().filter(|run| settled(run)).for_each(shorten);
    if fits(&runs) {
        return runs;
    }
    runs.iter_mut().for_each(shorten);
    while !fits(&runs) {
        let Some(oldest) = runs
            .iter()
            .enumerate()
            .min_by_key(|(_, run)| (!settled(run), run.ended_at.unwrap_or(run.updated_at)))
            .map(|(index, _)| index)
        else {
            break;
        };
        runs.remove(oldest);
    }
    runs
}

/// `text` trimmed to at most `max` characters, an ellipsis marking a cut.
fn short(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ── field helpers ───────────────────────────────────────────────────────────

/// Packed per-op sealed field chunks plus any single atomic field groups that
/// exceeded [`EDGE_OP_MAX_UNITS`] on their own and must never be enqueued.
#[derive(Default)]
struct PackedSealedChunks {
    chunks: Vec<BTreeMap<String, Value>>,
    skipped: Vec<(Vec<String>, usize)>,
}

/// Split a sealed field map into atomic write units: plain fields first (so
/// `id`, `botId`, and `e2e` lead on upserts/switches), then each sealed
/// `(field, fieldSealed)` pair kept together so both keys always share one op
/// and one HLC clock.
fn partition_sealed_groups(
    kind: &str,
    mut set: BTreeMap<String, Value>,
) -> Vec<BTreeMap<String, Value>> {
    let mut sealed_groups = Vec::new();
    if let Some(rule) = cypher_e2e::fields::rule(kind) {
        for sf in rule.sealed {
            let sealed_key = cypher_e2e::fields::sealed_name(sf.field);
            let mut group = BTreeMap::new();
            if let Some(v) = set.remove(sf.field) {
                group.insert(sf.field.to_string(), v);
            }
            if let Some(v) = set.remove(&sealed_key) {
                group.insert(sealed_key, v);
            }
            if !group.is_empty() {
                sealed_groups.push(group);
            }
        }
    }
    let mut groups: Vec<BTreeMap<String, Value>> = set
        .into_iter()
        .map(|(k, v)| BTreeMap::from([(k, v)]))
        .collect();
    groups.extend(sealed_groups);
    groups
}

/// The largest record write accepted (UTF-16 units), under the Edge's 16 Ki per-op cap
/// with room for the op envelope.
pub const RECORD_MAX_BYTES: usize = 14 * 1024;

fn check_record(kind: &str, id: &str, fields: &BTreeMap<String, Value>) -> Result<(), DocError> {
    // The Edge measures `JSON.stringify(op).length`: UTF-16 code units.
    let units = serde_json::to_string(fields)?.encode_utf16().count() + kind.len() + id.len();
    if units > RECORD_MAX_BYTES {
        return Err(DocError::Schema(format!(
            "{kind} row {id} is {units} characters; the registry takes at most {RECORD_MAX_BYTES}"
        )));
    }
    Ok(())
}

fn fields<const N: usize>(entries: [(&str, Value); N]) -> BTreeMap<String, Value> {
    entries
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
}

fn opt_str(value: Option<&str>) -> Value {
    match value {
        Some(v) => json!(v),
        None => Value::Null,
    }
}

fn opt_ms(value: Option<DateTime<Utc>>) -> Value {
    match value {
        Some(at) => json!(at.timestamp_millis()),
        None => Value::Null,
    }
}

fn row_to<T: serde::de::DeserializeOwned>(row: &RegistryRow) -> Option<T> {
    let value = Value::Object(row.fields.clone().into_iter().collect());
    match serde_json::from_value::<T>(value) {
        Ok(parsed) => Some(parsed),
        Err(err) => {
            tracing::warn!(kind = %row.kind, row = %row.id, error = %err, "skipping malformed registry row");
            None
        }
    }
}

// SessionStatus needs to serialize to the same strings the loro doc used
// ("idle"/"working"/…) — cypher_proto's serde derives already use camelCase;
// the compile-time check lives in the tests below.

#[cfg(test)]
mod tests;
