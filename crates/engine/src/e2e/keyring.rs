//! This device's end-to-end keys (docs/design/e2e-chats.md §3): the account
//! key ring kept in step with the TrustRoom's records, the handover of the
//! key to members that lack it, rotation after a removal, the recovery
//! passphrase, the receive-only allowance and the signed default for new
//! chats. Row keys (chat, workspace, store) are unwrapped here on demand
//! and cached in memory; nothing here touches the registry.
//!
//! Storage: the ring is one `cypher-secrets` secret beside the user's trust
//! chain (`{device_root}/trust/<user>/e2e-keys.json`); the newest verified
//! policy record (sticky, §3.10) sits in `e2e-state.json` next to it, and
//! every row key this device has seen (§3.4: a stale row can't take one
//! away) with the rows sealed under each key (§4.1's 2³⁰ budget) in
//! `e2e-rows.json`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cypher_e2e::keys::{envelopes_due, handover, rotate, verified_envelopes};
use cypher_e2e::policy::{self, ClientSeen, ReadinessInput};
use cypher_e2e::recovery::KdfParams;
use cypher_e2e::{
    AccountKey, AkRecord, AkRecords, ChainState, ContentKey, KeyEnvelope, KeyId, KeyRing, NewChats,
    PolicyRecord, RECOVERY, RecoveryKey, RecoveryRecord, RowE2e, RowKey, RowState, Switch,
};
use cypher_proto::{DeviceKeyState, DeviceKeyStatus, EncryptionPolicy, EncryptionState};
use cypher_trust::{DeviceKeys, TrustChain, now_ms};
use tokio::sync::watch;

use super::edge::{E2eEdge, E2eSnapshot, Swap};
use crate::util::lock;

/// Background re-read cadence when no live registry E2E head pushes arrive
/// (disconnected, or an older Worker without T2).
const RESYNC: Duration = Duration::from_secs(5 * 60);
/// Background re-read cadence while the registry session pushes E2E heads
/// (T2, docs/design/do-cost.md): changes arrive as [`RegistryE2e::Head`], so
/// this only bounds how long a lost push can go unnoticed.
const E2E_SAFETY: Duration = Duration::from_secs(60 * 60);

/// What the workspace registry session (or a `GET /trust/chain` response)
/// tells the E2E keyring's background sync about the account's E2E head (T2).
///
/// The head is a hint only: a sync still reads `/trust/e2e` over HTTPS and
/// verifies every record against the local trust chain, so a wrong or missing
/// hint can only delay a sync, never weaken verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryE2e {
    /// The registry session (re)joined. Until it reports an E2E head, it does
    /// not carry them (a Worker without T2 never does).
    Joined,
    /// The joined registry session reported the E2E head (`state.trust.e2e` or
    /// a `trust` frame after a key-record change).
    Head(cypher_sync::E2eHead),
    /// A `GET /trust/chain` response piggybacked `e2eHead`. Advances knowledge
    /// of the server's E2E revision and wakes on mismatch, without claiming
    /// that the registry socket is pushing live heads.
    ChainHead(cypher_sync::E2eHead),
    /// The registry session ended.
    Left,
}

/// What the keyring needs of device trust. [`crate::device_trust::DeviceTrust`]
/// is the real one.
pub trait TrustView: Send + Sync + 'static {
    fn device_keys(&self) -> Arc<DeviceKeys>;
    /// The verified chain this device holds.
    fn chain(&self) -> TrustChain;
    /// Ticks whenever the chain (or pairing) changes.
    fn changes(&self) -> watch::Receiver<u64>;
}

impl TrustView for crate::device_trust::DeviceTrust {
    fn device_keys(&self) -> Arc<DeviceKeys> {
        crate::device_trust::DeviceTrust::device_keys(self)
    }
    fn chain(&self) -> TrustChain {
        crate::device_trust::DeviceTrust::chain(self)
    }
    fn changes(&self) -> watch::Receiver<u64> {
        self.watch()
    }
}

/// Devices the registry saw say hello (`state.clients`).
pub type ClientsHook = Arc<dyn Fn() -> Option<Vec<ClientSeen>> + Send + Sync>;
/// Called after this device minted a new account-key version: the hosts
/// re-key what they host (§3.6).
pub type RotatedHook = Arc<dyn Fn(u32) + Send + Sync>;

#[derive(Default)]
struct State {
    ring: KeyRing,
    /// The TrustRoom's records as last read (unverified copies; every use
    /// verifies against the current chain).
    snapshot: E2eSnapshot,
    /// The newest verified policy this device has seen (never rolled back).
    policy: Option<PolicyRecord>,
    synced: bool,
    error: Option<String>,
    /// Every key this device has seen per row (`kind/id`), in order: a stale
    /// row served by the Edge can't take one away or roll writers back.
    row_keys: HashMap<(String, String), Vec<RowKey>>,
    /// Unwrapped row keys.
    opened: HashMap<(String, String, KeyId), ContentKey>,
    /// Rows sealed under each key by this device, across sessions (§4.1).
    seals: HashMap<KeyId, u64>,
}

/// `e2e-rows.json`: the seen row keys and the seal counts, kept across
/// restarts. Not secret (wrapped keys and counts), written private anyway.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct StoredRows {
    #[serde(default)]
    rows: Vec<StoredRowKeys>,
    #[serde(default)]
    seals: Vec<StoredSeals>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredRowKeys {
    kind: String,
    id: String,
    keys: Vec<RowKey>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredSeals {
    #[serde(with = "hex_key")]
    key: KeyId,
    sealed: u64,
}

mod hex_key {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(key: &[u8; 8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&key.iter().map(|b| format!("{b:02x}")).collect::<String>())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 8], D::Error> {
        let text = String::deserialize(d)?;
        let mut out = [0u8; 8];
        if text.len() != 16 {
            return Err(serde::de::Error::custom("key id"));
        }
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&text[2 * i..2 * i + 2], 16)
                .map_err(serde::de::Error::custom)?;
        }
        Ok(out)
    }
}

struct Inner {
    device_id: String,
    trust: Arc<dyn TrustView>,
    edge: Arc<dyn E2eEdge>,
    secret: cypher_secrets::Secret,
    state_path: PathBuf,
    rows_path: PathBuf,
    /// Serializes writes of `e2e-rows.json` (one temporary name per process).
    rows_write: Mutex<()>,
    /// A write of `e2e-rows.json` is due (debounced: a first read of many
    /// encrypted rows must not rewrite the file once per row).
    rows_dirty: std::sync::atomic::AtomicBool,
    /// Rows a key seals before its row is re-keyed (§4.1; tests lower it).
    rekey_after: std::sync::atomic::AtomicU64,
    state: Mutex<State>,
    changes: watch::Sender<u64>,
    sync_lock: tokio::sync::Mutex<()>,
    clients: Mutex<Option<ClientsHook>>,
    rotated: Mutex<Option<RotatedHook>>,
    background: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// [`RegistryE2e`] signals for the background sync (`spawn_sync`).
    registry_tx: tokio::sync::mpsc::UnboundedSender<RegistryE2e>,
    registry_rx: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<RegistryE2e>>>,
    /// Argon2id parameters for new recovery records (tests lower them).
    kdf: Mutex<Option<KdfParams>>,
}

/// The engine's end-to-end key ring. Cheap to clone.
#[derive(Clone)]
pub struct Keyring {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Keyring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keyring")
            .field("device_id", &self.inner.device_id)
            .finish_non_exhaustive()
    }
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct StoredState {
    #[serde(default)]
    policy: Option<PolicyRecord>,
}

fn user_dir(user_id: &str) -> String {
    user_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl Keyring {
    /// Load this user's stored ring (if any). Does not touch the network;
    /// see [`Self::spawn_sync`].
    pub fn open(
        device_root: &Path,
        user_id: &str,
        trust: Arc<dyn TrustView>,
        edge: Arc<dyn E2eEdge>,
    ) -> std::io::Result<Self> {
        let dir = device_root.join("trust").join(user_dir(user_id));
        std::fs::create_dir_all(&dir)?;
        let secret = cypher_secrets::Secret::new(dir.join("e2e-keys.json"));
        let ring = match secret.read()? {
            Some(bytes) => KeyRing::from_bytes(&bytes).unwrap_or_else(|refusal| {
                tracing::warn!(reason = refusal.reason(), "e2e: stored key ring unreadable");
                KeyRing::default()
            }),
            None => KeyRing::default(),
        };
        let state_path = dir.join("e2e-state.json");
        let stored: StoredState = std::fs::read(&state_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let rows_path = dir.join("e2e-rows.json");
        let rows: StoredRows = std::fs::read(&rows_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let device_id = trust.device_keys().device_id.clone();
        let (changes, _) = watch::channel(0);
        let (registry_tx, registry_rx) = tokio::sync::mpsc::unbounded_channel();
        Ok(Self {
            inner: Arc::new(Inner {
                device_id,
                trust,
                edge,
                secret,
                state_path,
                rows_path,
                rows_write: Mutex::new(()),
                rows_dirty: std::sync::atomic::AtomicBool::new(false),
                rekey_after: std::sync::atomic::AtomicU64::new(
                    cypher_e2e::envelope::REKEY_AFTER_SEALS,
                ),
                state: Mutex::new(State {
                    ring,
                    policy: stored.policy,
                    row_keys: rows
                        .rows
                        .into_iter()
                        .map(|row| ((row.kind, row.id), row.keys))
                        .collect(),
                    seals: rows
                        .seals
                        .into_iter()
                        .map(|seal| (seal.key, seal.sealed))
                        .collect(),
                    ..State::default()
                }),
                changes,
                sync_lock: tokio::sync::Mutex::new(()),
                clients: Mutex::new(None),
                rotated: Mutex::new(None),
                background: Mutex::new(None),
                registry_tx,
                registry_rx: Arc::new(tokio::sync::Mutex::new(registry_rx)),
                kdf: Mutex::new(None),
            }),
        })
    }

    pub fn device_id(&self) -> &str {
        &self.inner.device_id
    }

    pub fn set_clients_hook(&self, hook: ClientsHook) {
        *lock(&self.inner.clients) = Some(hook);
    }

    pub fn set_rotated_hook(&self, hook: RotatedHook) {
        *lock(&self.inner.rotated) = Some(hook);
    }

    /// Argon2id parameters for recovery records this device writes (tests:
    /// the minimum, so a debug build doesn't spend seconds per test).
    #[doc(hidden)]
    pub fn set_kdf_for_tests(&self, params: KdfParams) {
        *lock(&self.inner.kdf) = Some(params);
    }

    pub fn watch(&self) -> watch::Receiver<u64> {
        self.inner.changes.subscribe()
    }

    fn notify(&self) {
        self.inner.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn chain_state(&self) -> ChainState {
        ChainState::new(&self.inner.trust.chain())
    }

    fn keys(&self) -> Arc<DeviceKeys> {
        self.inner.trust.device_keys()
    }

    /// The account-key ring this device holds.
    pub fn ring(&self) -> KeyRing {
        lock(&self.inner.state).ring.clone()
    }

    /// Whether this device can read and host encrypted chats.
    pub fn holds_key(&self) -> bool {
        !lock(&self.inner.state).ring.is_empty()
    }

    /// The Worker var `E2E_NEW_CHATS` as last read.
    pub fn switch(&self) -> Switch {
        lock(&self.inner.state).snapshot.new_chats
    }

    /// Whether new chats this host creates are encrypted: the write path is
    /// on, this device holds the key, and the signed default says so.
    pub fn new_chats_encrypted(&self) -> bool {
        let state = lock(&self.inner.state);
        state.snapshot.new_chats != Switch::Off
            && !state.ring.is_empty()
            && state
                .policy
                .as_ref()
                .is_some_and(|p| p.new_chats == NewChats::Encrypted)
    }

    fn persist_ring(&self, ring: &KeyRing) {
        if let Err(err) = self.inner.secret.write(&ring.to_bytes()) {
            tracing::warn!(error = %err, "e2e: failed to save the key ring");
        }
    }

    fn persist_state(&self, policy: Option<&PolicyRecord>) {
        let stored = StoredState {
            policy: policy.cloned(),
        };
        let bytes = serde_json::to_vec(&stored).expect("state serializes");
        if let Err(err) = cypher_secrets::write_private(&self.inner.state_path, &bytes) {
            tracing::warn!(error = %err, "e2e: failed to save the encryption state");
        }
    }

    /// The seen row keys and seal counts as stored.
    fn rows_bytes(state: &State) -> Vec<u8> {
        let mut rows: Vec<StoredRowKeys> = state
            .row_keys
            .iter()
            .map(|((kind, id), keys)| StoredRowKeys {
                kind: kind.clone(),
                id: id.clone(),
                keys: keys.clone(),
            })
            .collect();
        rows.sort_by(|a, b| (&a.kind, &a.id).cmp(&(&b.kind, &b.id)));
        let mut seals: Vec<StoredSeals> = state
            .seals
            .iter()
            .map(|(key, sealed)| StoredSeals {
                key: *key,
                sealed: *sealed,
            })
            .collect();
        seals.sort_by_key(|seal| seal.key);
        serde_json::to_vec(&StoredRows { rows, seals }).expect("rows serialize")
    }

    /// The seen keys or seal counts changed: write them within a second.
    fn rows_changed(&self) {
        use std::sync::atomic::Ordering;
        if self.inner.rows_dirty.swap(true, Ordering::AcqRel) {
            return; // a write is already due
        }
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let keyring = self.clone();
                runtime.spawn(async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    keyring.flush_rows();
                });
            }
            Err(_) => self.flush_rows(),
        }
    }

    /// Write `e2e-rows.json` now if anything changed.
    pub fn flush_rows(&self) {
        use std::sync::atomic::Ordering;
        let _write = lock(&self.inner.rows_write);
        if !self.inner.rows_dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        let bytes = Self::rows_bytes(&lock(&self.inner.state));
        if let Err(err) = cypher_secrets::write_private(&self.inner.rows_path, &bytes) {
            tracing::warn!(error = %err, "e2e: failed to save the seen row keys");
        }
    }

    /// Forget every key (sign-out).
    pub fn forget(&self) {
        let _ = self.inner.secret.delete();
        let _ = std::fs::remove_file(&self.inner.state_path);
        let _ = std::fs::remove_file(&self.inner.rows_path);
        self.inner
            .rows_dirty
            .store(false, std::sync::atomic::Ordering::Release);
        *lock(&self.inner.state) = State::default();
        self.notify();
    }

    // ── sync ────────────────────────────────────────────────────────────────

    /// Feed the background sync what the registry session (or a chain read)
    /// reports about the account's E2E head (T2).
    pub fn registry_signal(&self, signal: RegistryE2e) {
        let _ = self.inner.registry_tx.send(signal);
    }

    fn sync_rev(&self) -> (bool, Option<u64>) {
        let state = lock(&self.inner.state);
        (state.synced, state.snapshot.rev)
    }

    fn trust_fingerprint(&self) -> (usize, Option<[u8; 32]>, [u8; 32]) {
        let chain = self.inner.trust.chain();
        let dh_pub = self.inner.trust.device_keys().dh_public();
        (chain.entries().len(), chain.head(), dh_pub)
    }

    /// Sync once on startup (to learn `E2E_NEW_CHATS` and initial snapshot),
    /// then pace reads by [`RegistryE2e`] head signals ([`E2E_SAFETY`] while
    /// the registry session carries E2E heads, [`RESYNC`] otherwise) and wake
    /// immediately whenever the trust chain itself changes or a reported E2E
    /// head revision differs from the last synced snapshot.
    pub fn spawn_sync(&self) {
        let weak = Arc::downgrade(&self.inner);
        let registry_rx = self.inner.registry_rx.clone();
        let mut chain_changes = self.inner.trust.changes();
        let mut last_trust = self.trust_fingerprint();
        let task = tokio::spawn(async move {
            // A replaced task releases the receiver when it is aborted.
            let mut signals = registry_rx.lock_owned().await;
            let mut delay = Duration::from_secs(5);
            // The joined registry session has reported an E2E head.
            let mut carried = false;
            let mut due = tokio::time::Instant::now();
            let mut last_ok: Option<tokio::time::Instant> = None;
            let mut failing = false;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep_until(due) => {
                        let Some(inner) = weak.upgrade() else { return };
                        let keyring = Keyring { inner };
                        last_trust = keyring.trust_fingerprint();
                        let ok = match keyring.sync().await {
                            Ok(()) => true,
                            Err(err) => {
                                tracing::debug!(error = %err, "e2e: key sync failed");
                                false
                            }
                        };
                        drop(keyring);
                        let now = tokio::time::Instant::now();
                        if ok {
                            delay = Duration::from_secs(5);
                            failing = false;
                            last_ok = Some(now);
                            due = now + if carried { E2E_SAFETY } else { RESYNC };
                        } else {
                            delay = (delay * 2).min(Duration::from_secs(300));
                            failing = true;
                            due = now + delay;
                        }
                    }
                    signal = signals.recv() => {
                        let Some(signal) = signal else { return };
                        let now = tokio::time::Instant::now();
                        match signal {
                            RegistryE2e::Head(head) => {
                                carried = true;
                                let Some(inner) = weak.upgrade() else { return };
                                let (synced, last_rev) = Keyring { inner }.sync_rev();
                                if !synced || last_rev != Some(head.rev) {
                                    tracing::debug!(
                                        rev = head.rev,
                                        last_rev = ?last_rev,
                                        synced,
                                        "e2e: head moved; syncing"
                                    );
                                    due = now;
                                } else if !failing && let Some(at) = last_ok {
                                    // In step: the registry head carries changes.
                                    due = at + E2E_SAFETY;
                                }
                            }
                            RegistryE2e::ChainHead(head) => {
                                let Some(inner) = weak.upgrade() else { return };
                                let (synced, last_rev) = Keyring { inner }.sync_rev();
                                if !synced || last_rev != Some(head.rev) {
                                    tracing::debug!(
                                        rev = head.rev,
                                        last_rev = ?last_rev,
                                        synced,
                                        "e2e: chain-piggybacked head moved; syncing"
                                    );
                                    due = now;
                                } else if carried && !failing && let Some(at) = last_ok {
                                    due = at + E2E_SAFETY;
                                }
                            }
                            RegistryE2e::Joined | RegistryE2e::Left => {
                                carried = false;
                                due = due.min(now + RESYNC);
                            }
                        }
                    }
                    changed = chain_changes.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let Some(inner) = weak.upgrade() else { return };
                        let current = Keyring { inner }.trust_fingerprint();
                        // Only wake when the chain or local keys actually changed;
                        // routine no-op trust polls still tick `changes`, and their
                        // piggybacked `e2eHead` arrives as `RegistryE2e::ChainHead`.
                        if current != last_trust {
                            last_trust = current;
                            due = tokio::time::Instant::now();
                        }
                    }
                }
            }
        });
        if let Some(previous) = lock(&self.inner.background).replace(task) {
            previous.abort();
        }
    }

    pub fn shutdown(&self) {
        if let Some(task) = lock(&self.inner.background).take() {
            task.abort();
        }
        self.flush_rows();
    }

    /// Read the TrustRoom's records and act on them: open an envelope sealed
    /// to this device, keep the newest policy, hand the key to members
    /// without one, rotate after a removal, write the default under `auto`.
    pub async fn sync(&self) -> Result<(), String> {
        let _guard = self.inner.sync_lock.lock().await;
        let result = self.sync_locked().await;
        {
            let mut state = lock(&self.inner.state);
            match &result {
                Ok(()) => {
                    state.synced = true;
                    state.error = None;
                }
                Err(err) => state.error = Some(err.clone()),
            }
        }
        self.notify();
        result
    }

    async fn sync_locked(&self) -> Result<(), String> {
        for _ in 0..3 {
            let snapshot = self.inner.edge.fetch().await?;
            self.adopt(snapshot)?;
            if self.act().await? {
                continue; // wrote something; read the result back
            }
            return Ok(());
        }
        Ok(())
    }

    /// Take in a fetched snapshot: verify, open what is ours, keep policy.
    fn adopt(&self, snapshot: E2eSnapshot) -> Result<(), String> {
        let chain = self.chain_state();
        let records = verified_records(&chain, &snapshot.keys);
        let mut state = lock(&self.inner.state);
        // Open the newest envelope sealed to this device when the ring
        // lacks the newest version.
        if let Some(newest) = records.newest()
            && state.ring.get(newest.version).is_none()
        {
            match KeyRing::unlock_device(&self.keys(), &chain, &records, &snapshot.envelopes) {
                Ok(ring) => {
                    state.ring.merge(ring);
                    let ring = state.ring.clone();
                    drop(state);
                    self.persist_ring(&ring);
                    tracing::info!(version = newest.version, "e2e: account key received");
                    state = lock(&self.inner.state);
                }
                Err(refusal) => {
                    // Walk forward from a held version is not possible (the
                    // ring only goes back); wait for an envelope.
                    tracing::debug!(
                        reason = refusal.reason(),
                        "e2e: no envelope for this device yet"
                    );
                }
            }
        }
        // Policy: the newest verified one wins and sticks.
        let fetched = snapshot
            .policy
            .clone()
            .filter(|record| record.verify(&chain).is_ok());
        let held = state.policy.clone();
        let newest = policy::newest(held.clone(), fetched);
        if newest != held {
            state.policy = newest.clone();
            drop(state);
            self.persist_state(newest.as_ref());
            state = lock(&self.inner.state);
        }
        state.snapshot = snapshot;
        Ok(())
    }

    /// What this device owes the group after a read; true when it wrote.
    async fn act(&self) -> Result<bool, String> {
        let chain = self.chain_state();
        let keys = self.keys();
        let full_control = chain.full_control_now(&keys.device_id).is_some();
        if !full_control {
            return Ok(false);
        }
        let (snapshot, ring) = {
            let state = lock(&self.inner.state);
            (state.snapshot.clone(), state.ring.clone())
        };
        let records = verified_records(&chain, &snapshot.keys);
        let Some(newest) = records.newest() else {
            return Ok(false);
        };
        if ring.get(newest.version).is_none() {
            return Ok(false);
        }
        let envelopes = verified_envelopes(&chain, &records, &snapshot.envelopes);
        let recovery = snapshot
            .recovery
            .clone()
            .filter(|record| record.verify(&chain).is_ok());
        // A removal since the newest version was minted: rotate (§3.6).
        if records.rotation_due(&chain) {
            let rotation = rotate(
                &keys,
                &chain,
                &ring,
                &records,
                &envelopes,
                recovery.as_ref(),
                now_ms(),
            )
            .map_err(|r| format!("rotation: {}", r.reason()))?;
            match self
                .inner
                .edge
                .post_key(records.head(), &rotation.record, &rotation.envelopes)
                .await?
            {
                Swap::Done => {
                    let version = rotation.key.version();
                    {
                        let mut state = lock(&self.inner.state);
                        state.ring.insert(rotation.key);
                        let ring = state.ring.clone();
                        drop(state);
                        self.persist_ring(&ring);
                    }
                    tracing::info!(version, "e2e: rotated the account key after a removal");
                    if let Some(hook) = lock(&self.inner.rotated).clone() {
                        hook(version);
                    }
                }
                Swap::Conflict => {
                    tracing::info!("e2e: another device rotated first");
                }
            }
            return Ok(true);
        }
        // Members without an envelope for the newest version (§3.5).
        let due = handover(&keys, &chain, &ring, &envelopes, now_ms())
            .map_err(|r| format!("handover: {}", r.reason()))?;
        let mut wrote = false;
        if !due.is_empty() {
            tracing::info!(count = due.len(), "e2e: handing the account key to members");
            self.inner.edge.put_envelopes(&due).await?;
            wrote = true;
        }
        // A policy this device verified earlier whose signer has since left
        // full control: sign it again (no passphrase needed). The recovery
        // record's equivalent is left to Settings: only a record this device
        // verified itself may be re-signed, never one the Edge serves.
        if let Some(raw) = snapshot.policy.as_ref()
            && raw.verify(&chain).is_err()
            && lock(&self.inner.state).policy.as_ref() == Some(raw)
        {
            let resigned = raw.resign(&keys, now_ms());
            if self.inner.edge.put_policy(raw.rev, &resigned).await? == Swap::Done {
                wrote = true;
            }
        }
        // `auto`: write the default once every active device can read.
        if snapshot.new_chats == Switch::Auto && lock(&self.inner.state).policy.is_none() {
            let readiness = policy::readiness(&self.readiness_input(&chain, &records, &envelopes));
            if policy::auto_policy_due(&readiness, None) {
                let at = now_ms();
                let record = PolicyRecord::create(&keys, 1, NewChats::Encrypted, at, at);
                if self.inner.edge.put_policy(0, &record).await? == Swap::Done {
                    tracing::info!("e2e: every device can read; new chats are encrypted");
                    wrote = true;
                }
            }
        }
        Ok(wrote)
    }

    fn readiness_input(
        &self,
        chain: &ChainState,
        records: &AkRecords,
        envelopes: &[KeyEnvelope],
    ) -> ReadinessInput {
        let state = lock(&self.inner.state);
        let clients = lock(&self.inner.clients)
            .clone()
            .and_then(|hook| hook())
            .unwrap_or_default();
        let recovery = state
            .snapshot
            .recovery
            .as_ref()
            .is_some_and(|record| record.verify(chain).is_ok());
        ReadinessInput::from_chain(
            state.snapshot.new_chats,
            chain.chain(),
            records.newest().map(|r| r.version),
            recovery,
            envelopes,
            clients,
            now_ms(),
        )
    }

    // ── what the owner does ─────────────────────────────────────────────────

    fn require_full_control(&self, chain: &ChainState) -> Result<(), String> {
        if chain.full_control_now(&self.inner.device_id).is_none() {
            return Err("Only a device with full control in your device group can do this.".into());
        }
        Ok(())
    }

    fn recovery_record(
        &self,
        passphrase: &str,
        rev: u32,
    ) -> Result<(RecoveryRecord, RecoveryKey), String> {
        let keys = self.keys();
        let custom = lock(&self.inner.kdf).clone();
        let result = match custom {
            Some(mut kdf) => {
                kdf.salt = KdfParams::generate().salt;
                cypher_e2e::recovery::validate(passphrase)
                    .and_then(|phrase| RecoveryKey::derive(&phrase, &kdf).map(|key| (kdf, key)))
                    .and_then(|(kdf, key)| {
                        RecoveryRecord::create(&keys, rev, kdf, key.public(), now_ms())
                            .map(|record| (record, key))
                    })
            }
            None => cypher_e2e::recovery::validate(passphrase)
                .and_then(|phrase| RecoveryRecord::set_up(&keys, &phrase, rev, now_ms())),
        };
        result.map_err(|r| refusal_text(r).to_string())
    }

    /// Settings → Encryption → Turn on encryption: AK v1 (if none exists)
    /// sealed to every full-control member and to the recovery key, and the
    /// recovery record.
    pub async fn set_up(&self, passphrase: &str) -> Result<EncryptionState, String> {
        {
            let _guard = self.inner.sync_lock.lock().await;
            let snapshot = self.inner.edge.fetch().await?;
            self.adopt(snapshot.clone())?;
            let chain = self.chain_state();
            self.require_full_control(&chain)?;
            if snapshot.new_chats == Switch::Off {
                return Err("Encryption isn't available on this server yet.".into());
            }
            let records = verified_records(&chain, &snapshot.keys);
            let keys = self.keys();
            if records.is_empty() {
                let ak = AccountKey::generate(1);
                let record = AkRecord::mint(&keys, &chain, &ak, None, now_ms())
                    .map_err(|r| r.reason().to_string())?;
                let mut envelopes = Vec::new();
                for recipient in envelopes_due(&chain, 1, &[]) {
                    envelopes.push(
                        KeyEnvelope::seal(&keys, &ak, &recipient.id, recipient.dh_pub, now_ms())
                            .map_err(|r| r.reason().to_string())?,
                    );
                }
                match self.inner.edge.post_key(0, &record, &envelopes).await? {
                    Swap::Done => {
                        let mut state = lock(&self.inner.state);
                        state.ring.insert(ak);
                        let ring = state.ring.clone();
                        drop(state);
                        self.persist_ring(&ring);
                    }
                    Swap::Conflict => {
                        return Err(
                            "Another device turned on encryption at the same time; try again."
                                .into(),
                        );
                    }
                }
            } else if !self.holds_key() {
                return Err("Encryption is already on. Unlock it with your recovery passphrase or wait for one of your devices to share the key.".into());
            }
            let current_rev = snapshot.recovery.as_ref().map_or(0, |r| r.rev);
            self.write_recovery(passphrase, current_rev).await?;
        }
        self.sync().await?;
        Ok(self.state())
    }

    async fn write_recovery(&self, passphrase: &str, current_rev: u32) -> Result<(), String> {
        let (record, recovery) = self.recovery_record(passphrase, current_rev + 1)?;
        let ring = self.ring();
        let ak = ring.newest().ok_or("This device doesn't hold the key.")?;
        let envelope = KeyEnvelope::seal(&self.keys(), ak, RECOVERY, recovery.public(), now_ms())
            .map_err(|r| r.reason().to_string())?;
        match self
            .inner
            .edge
            .put_recovery(current_rev, &record, &[envelope])
            .await?
        {
            Swap::Done => Ok(()),
            Swap::Conflict => {
                Err("The recovery passphrase was changed on another device; try again.".into())
            }
        }
    }

    /// Change the recovery passphrase (holding the key is the authority).
    pub async fn change_recovery(&self, passphrase: &str) -> Result<EncryptionState, String> {
        {
            let _guard = self.inner.sync_lock.lock().await;
            let snapshot = self.inner.edge.fetch().await?;
            self.adopt(snapshot.clone())?;
            self.require_full_control(&self.chain_state())?;
            if !self.holds_key() {
                return Err("This device doesn't hold the key.".into());
            }
            let current_rev = snapshot.recovery.as_ref().map_or(0, |r| r.rev);
            self.write_recovery(passphrase, current_rev).await?;
        }
        self.sync().await?;
        Ok(self.state())
    }

    /// Unlock with the recovery passphrase: open the newest `recovery`
    /// envelope and walk the ring (a member then writes its own envelope).
    pub async fn unlock(&self, passphrase: &str) -> Result<EncryptionState, String> {
        {
            let _guard = self.inner.sync_lock.lock().await;
            let snapshot = self.inner.edge.fetch().await?;
            self.adopt(snapshot.clone())?;
            let chain = self.chain_state();
            let record = snapshot
                .recovery
                .clone()
                .ok_or("No recovery passphrase is set for this account.")?;
            record.verify(&chain).map_err(|r| {
                // A device outside the group holds no chain to check the
                // record against (device trust adopts the server's chain
                // only through a pairing welcome).
                if chain.chain().member(&self.inner.device_id).is_none() {
                    UNLOCK_NEEDS_PAIRING.to_string()
                } else {
                    format!("The recovery record can't be trusted ({}).", r.reason())
                }
            })?;
            let recovery = record
                .unlock(passphrase)
                .map_err(|r| refusal_text(r).to_string())?;
            let records = verified_records(&chain, &snapshot.keys);
            let ring = KeyRing::unlock_recovery(&recovery, &chain, &records, &snapshot.envelopes)
                .map_err(|r| refusal_text(r).to_string())?;
            let mut state = lock(&self.inner.state);
            state.ring.merge(ring);
            let ring = state.ring.clone();
            drop(state);
            self.persist_ring(&ring);
        }
        // A member writes its own envelope on the next pass (handover).
        self.sync().await?;
        Ok(self.state())
    }

    /// Settings → Rotate keys: mint the next version now.
    pub async fn rotate_now(&self) -> Result<EncryptionState, String> {
        {
            let _guard = self.inner.sync_lock.lock().await;
            let snapshot = self.inner.edge.fetch().await?;
            self.adopt(snapshot.clone())?;
            let chain = self.chain_state();
            self.require_full_control(&chain)?;
            let records = verified_records(&chain, &snapshot.keys);
            let ring = self.ring();
            let envelopes = verified_envelopes(&chain, &records, &snapshot.envelopes);
            let recovery = snapshot
                .recovery
                .clone()
                .filter(|r| r.verify(&chain).is_ok());
            let rotation = rotate(
                &self.keys(),
                &chain,
                &ring,
                &records,
                &envelopes,
                recovery.as_ref(),
                now_ms(),
            )
            .map_err(|r| refusal_text(r).to_string())?;
            match self
                .inner
                .edge
                .post_key(records.head(), &rotation.record, &rotation.envelopes)
                .await?
            {
                Swap::Done => {
                    let version = rotation.key.version();
                    let mut state = lock(&self.inner.state);
                    state.ring.insert(rotation.key);
                    let ring = state.ring.clone();
                    drop(state);
                    self.persist_ring(&ring);
                    if let Some(hook) = lock(&self.inner.rotated).clone() {
                        hook(version);
                    }
                }
                Swap::Conflict => return Err("Another device rotated the keys first.".into()),
            }
        }
        self.sync().await?;
        Ok(self.state())
    }

    /// Let a receive-only member read encrypted chats: its envelope is the
    /// allowance (rotations re-seal to it).
    pub async fn allow_device(&self, device_id: &str) -> Result<EncryptionState, String> {
        {
            let _guard = self.inner.sync_lock.lock().await;
            let snapshot = self.inner.edge.fetch().await?;
            self.adopt(snapshot)?;
            let chain = self.chain_state();
            self.require_full_control(&chain)?;
            let member = chain
                .chain()
                .member(device_id)
                .ok_or("That device isn't in your device group.")?
                .clone();
            let ring = self.ring();
            let ak = ring.newest().ok_or("This device doesn't hold the key.")?;
            let envelope = KeyEnvelope::seal(&self.keys(), ak, &member.id, member.dh_pub, now_ms())
                .map_err(|r| r.reason().to_string())?;
            self.inner.edge.put_envelopes(&[envelope]).await?;
        }
        self.sync().await?;
        Ok(self.state())
    }

    /// Settings → Encrypt new chats (O2's "by hand"), or back to plaintext
    /// (§15 Q8): a new signed policy record.
    pub async fn set_new_chats(&self, encrypted: bool) -> Result<EncryptionState, String> {
        {
            let _guard = self.inner.sync_lock.lock().await;
            let snapshot = self.inner.edge.fetch().await?;
            self.adopt(snapshot.clone())?;
            self.require_full_control(&self.chain_state())?;
            if encrypted && snapshot.new_chats == Switch::Off {
                return Err("Encryption isn't available on this server yet.".into());
            }
            if encrypted && !self.holds_key() {
                return Err("Turn on encryption first.".into());
            }
            let held = lock(&self.inner.state).policy.clone();
            let rev = held
                .as_ref()
                .map_or(0, |p| p.rev)
                .max(snapshot.policy.as_ref().map_or(0, |p| p.rev));
            let at = now_ms();
            let record = PolicyRecord::create(
                &self.keys(),
                rev + 1,
                if encrypted {
                    NewChats::Encrypted
                } else {
                    NewChats::Plain
                },
                at,
                at,
            );
            match self.inner.edge.put_policy(rev, &record).await? {
                Swap::Done => {
                    lock(&self.inner.state).policy = Some(record.clone());
                    self.persist_state(Some(&record));
                }
                Swap::Conflict => {
                    return Err("The setting changed on another device; try again.".into());
                }
            }
        }
        self.sync().await?;
        Ok(self.state())
    }

    // ── row keys ────────────────────────────────────────────────────────────

    /// The `e2e` field of a new encrypted row hosted here, its key cached.
    /// `None` when this device holds no account key (§10.2: plaintext).
    pub fn mint_row(&self, kind: &str, id: &str) -> Option<RowE2e> {
        self.mint_row_in(kind, id, RowState::On, Some(now_ms()))
    }

    /// The `e2e` field of a row this host starts converting (§9.3 step 2):
    /// a fresh key, `state: converting`, no `since` yet.
    pub fn mint_converting(&self, kind: &str, id: &str) -> Option<RowE2e> {
        self.mint_row_in(kind, id, RowState::Converting, None)
    }

    fn mint_row_in(
        &self,
        kind: &str,
        id: &str,
        row_state: RowState,
        since: Option<u64>,
    ) -> Option<RowE2e> {
        let minted = {
            let mut state = lock(&self.inner.state);
            let ak = state.ring.newest()?.clone();
            let (e2e, key) = RowE2e::mint(&ak, kind, id, row_state, since);
            let row = (kind.to_string(), id.to_string());
            state.row_keys.insert(row.clone(), e2e.keys.clone());
            state.opened.insert((row.0, row.1, key.id()), key);
            e2e
        };
        self.rows_changed();
        Some(minted)
    }

    /// Re-key a hosted row under the newest account key (§3.6); `None` when
    /// it already writes with it or no key is held.
    pub fn rekey_row(&self, kind: &str, id: &str, e2e: &RowE2e) -> Option<RowE2e> {
        self.rekey_row_if(kind, id, e2e, false)
    }

    /// Give a hosted row a fresh key under the newest account key whatever
    /// key it writes with now (§4.1: the 2³⁰-seal budget is spent).
    pub fn rekey_row_now(&self, kind: &str, id: &str, e2e: &RowE2e) -> Option<RowE2e> {
        self.rekey_row_if(kind, id, e2e, true)
    }

    fn rekey_row_if(&self, kind: &str, id: &str, e2e: &RowE2e, always: bool) -> Option<RowE2e> {
        let next = {
            let mut state = lock(&self.inner.state);
            let ak = state.ring.newest()?.clone();
            if !always && e2e.keys.last().is_some_and(|last| last.ak >= ak.version()) {
                return None;
            }
            let mut next = e2e.clone();
            let row = (kind.to_string(), id.to_string());
            let seen = state.row_keys.get(&row).cloned().unwrap_or_default();
            next.keys = RowE2e::union(&seen, &next.keys);
            let key = next.rekey(&ak, kind, id);
            state.row_keys.insert(row.clone(), next.keys.clone());
            state.opened.insert((row.0, row.1, key.id()), key);
            next
        };
        self.rows_changed();
        Some(next)
    }

    /// Count `count` more rows sealed under `key` by this device and return
    /// the total across sessions (§4.1).
    pub fn note_seals(&self, key: KeyId, count: u64) -> u64 {
        if count == 0 {
            return lock(&self.inner.state)
                .seals
                .get(&key)
                .copied()
                .unwrap_or(0);
        }
        let total = {
            let mut state = lock(&self.inner.state);
            let total = state.seals.entry(key).or_insert(0);
            *total = total.saturating_add(count);
            *total
        };
        self.rows_changed();
        total
    }

    /// Whether a key has sealed its budget of rows (§4.1): its row is due
    /// for a fresh key.
    pub fn seal_budget_spent(&self, total: u64) -> bool {
        total
            >= self
                .inner
                .rekey_after
                .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[doc(hidden)]
    pub fn set_rekey_after_for_tests(&self, seals: u64) {
        self.inner
            .rekey_after
            .store(seals, std::sync::atomic::Ordering::Relaxed);
    }

    /// The keys of `kind/id` this device holds: every key it has seen for
    /// the row, opened with the ring; the write key is the newest of them.
    pub fn row_keys(
        &self,
        kind: &str,
        id: &str,
        e2e: &RowE2e,
    ) -> (Vec<ContentKey>, Option<ContentKey>) {
        let mut changed = false;
        let opened = {
            let mut state = lock(&self.inner.state);
            let row = (kind.to_string(), id.to_string());
            let seen = state.row_keys.get(&row).cloned().unwrap_or_default();
            let keys = RowE2e::union(&seen, &e2e.keys);
            if keys.len() != seen.len() {
                state.row_keys.insert(row.clone(), keys.clone());
                changed = true;
            }
            let mut read = Vec::with_capacity(keys.len());
            for key in &keys {
                let slot = (row.0.clone(), row.1.clone(), key.id);
                if let Some(open) = state.opened.get(&slot) {
                    read.push(open.clone());
                    continue;
                }
                let Some(ak) = state.ring.get(key.ak) else {
                    continue;
                };
                match cypher_e2e::wrap::unwrap_key(ak, kind, id, key.id, &key.wrap) {
                    Ok(open) => {
                        state.opened.insert(slot, open.clone());
                        read.push(open);
                    }
                    Err(refusal) => {
                        tracing::warn!(
                            kind,
                            row = id,
                            reason = refusal.reason(),
                            "e2e: a row key didn't open"
                        );
                    }
                }
            }
            let write = keys
                .last()
                .and_then(|last| read.iter().find(|k| k.id() == last.id).cloned());
            (read, write)
        };
        if changed {
            self.rows_changed();
        }
        opened
    }

    // ── status ──────────────────────────────────────────────────────────────

    /// Whether `device_id` holds an envelope for the newest version under
    /// its current chain key (migration's "can the target read?", §10.2).
    pub fn device_can_read(&self, device_id: &str) -> bool {
        if device_id == self.inner.device_id {
            return self.holds_key();
        }
        let chain = self.chain_state();
        let snapshot = lock(&self.inner.state).snapshot.clone();
        let records = verified_records(&chain, &snapshot.keys);
        let Some(newest) = records.newest() else {
            return false;
        };
        let Some(member) = chain.chain().member(device_id) else {
            return false;
        };
        verified_envelopes(&chain, &records, &snapshot.envelopes)
            .iter()
            .any(|e| e.version == newest.version && e.is_for(&member.id, &member.dh_pub))
    }

    pub fn state(&self) -> EncryptionState {
        let chain = self.chain_state();
        let (snapshot, ring, policy, synced, error) = {
            let state = lock(&self.inner.state);
            (
                state.snapshot.clone(),
                state.ring.clone(),
                state.policy.clone(),
                state.synced,
                state.error.clone(),
            )
        };
        let records = verified_records(&chain, &snapshot.keys);
        let envelopes = verified_envelopes(&chain, &records, &snapshot.envelopes);
        let readiness = policy::readiness(&self.readiness_input(&chain, &records, &envelopes));
        let newest = records.newest().map(|r| r.version);
        let holds = |id: &str, dh: &[u8; 32]| {
            newest.is_some_and(|v| envelopes.iter().any(|e| e.version == v && e.is_for(id, dh)))
        };
        let seen: HashMap<String, u64> = lock(&self.inner.clients)
            .clone()
            .and_then(|hook| hook())
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.device, c.at))
            .collect();
        let devices = device_statuses(
            chain.chain().members().map(|member| MemberKey {
                id: &member.id,
                name: &member.name,
                receive_only: chain.chain().is_receive_only(&member.id),
                holds: holds(&member.id, &member.dh_pub),
            }),
            &readiness,
            &seen,
            &self.inner.device_id,
        );
        let missing = readiness
            .missing
            .iter()
            .map(|m| {
                serde_json::to_value(m)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default()
            })
            .collect();
        EncryptionState {
            switch: snapshot.new_chats.as_str().to_string(),
            member: chain.full_control_now(&self.inner.device_id).is_some(),
            key_held: !ring.is_empty(),
            key_version: ring.newest().map(AccountKey::version),
            // For display only: a device outside the group can't verify the
            // records, yet must not read "off" while chats are encrypted.
            published_version: newest
                .unwrap_or(0)
                .max(snapshot.keys.iter().map(|r| r.version).max().unwrap_or(0)),
            recovery_set: snapshot
                .recovery
                .as_ref()
                .is_some_and(|r| r.verify(&chain).is_ok()),
            new_chats_encrypted: self.new_chats_encrypted(),
            policy: policy.map(|p| EncryptionPolicy {
                new_chats: p.new_chats.as_str().to_string(),
                since: p.since,
                rev: p.rev,
            }),
            ready: readiness.ready,
            missing,
            devices,
            synced,
            error,
        }
    }
}

/// One member of the chain as Settings lists it ([`device_statuses`]).
pub struct MemberKey<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub receive_only: bool,
    /// It holds an envelope for the newest account-key version.
    pub holds: bool,
}

/// Settings' device lines (docs/design/e2e-chats.md §8.2, §11): every chain
/// member, then every other active device that blocks the default. A member
/// whose registry hello lacks `e2e1` reads as an older Cypher even while it
/// holds an envelope: a shipped iPhone in the group is handed one
/// automatically but can't open it. `seen` is the registry's last hello per
/// device. Pure.
pub fn device_statuses<'a>(
    members: impl IntoIterator<Item = MemberKey<'a>>,
    readiness: &policy::Readiness,
    seen: &HashMap<String, u64>,
    self_id: &str,
) -> Vec<DeviceKeyStatus> {
    let blocker = |id: &str| readiness.blockers.iter().find(|b| b.device == id);
    let mut devices: Vec<DeviceKeyStatus> = members
        .into_iter()
        .map(|member| {
            let older =
                blocker(member.id).is_some_and(|b| b.reason == policy::BlockReason::OlderCypher);
            let state = if older {
                DeviceKeyState::OlderCypher
            } else if member.holds {
                DeviceKeyState::CanRead
            } else if member.receive_only {
                DeviceKeyState::ReceiveOnly
            } else {
                DeviceKeyState::WaitingForKey
            };
            DeviceKeyStatus {
                device_id: member.id.to_string(),
                name: Some(member.name.to_string()),
                state,
                seen_at: seen.get(member.id).copied(),
                blocks_default: blocker(member.id).is_some(),
                is_self: member.id == self_id,
            }
        })
        .collect();
    for blocker in &readiness.blockers {
        if devices.iter().any(|d| d.device_id == blocker.device) {
            continue;
        }
        devices.push(DeviceKeyStatus {
            device_id: blocker.device.clone(),
            name: None,
            state: match blocker.reason {
                policy::BlockReason::OlderCypher => DeviceKeyState::OlderCypher,
                policy::BlockReason::NotInGroup => DeviceKeyState::NotInGroup,
                policy::BlockReason::NoKey => DeviceKeyState::WaitingForKey,
            },
            seen_at: Some(blocker.seen_at),
            blocks_default: true,
            is_self: blocker.device == self_id,
        });
    }
    devices
}

/// The records that verify, oldest first; a gap or a bad record leaves the
/// verified prefix (a device never trusts what it can't check).
fn verified_records(chain: &ChainState, records: &[AkRecord]) -> AkRecords {
    let mut sorted: Vec<AkRecord> = records.to_vec();
    sorted.sort_by_key(|r| r.version);
    sorted.dedup_by_key(|r| r.version);
    let mut prefix = Vec::new();
    for record in sorted {
        if record.version != prefix.len() as u32 + 1 || record.verify(chain).is_err() {
            break;
        }
        prefix.push(record);
    }
    AkRecords::verify(chain, prefix).unwrap_or_default()
}

/// The owner-facing sentence for a refusal.
/// `UnlockEncryption` on a device outside the device group.
pub const UNLOCK_NEEDS_PAIRING: &str =
    "Pair this device with your others first: until then it can't check your recovery record.";

pub fn refusal_text(refusal: cypher_e2e::Refusal) -> &'static str {
    use cypher_e2e::Refusal::*;
    match refusal {
        WrongPassphrase => "That passphrase doesn't open your keys.",
        PassphraseTooShort => "Use at least 12 characters.",
        BadKdfParams => "The recovery record uses settings this device can't use.",
        NoEnvelope | EnvelopeOpenFailed => "No key for this device yet.",
        UnknownAccountKey => "This device doesn't hold the key.",
        SignerNotMember | SignerReceiveOnly => "Only a device with full control can do this.",
        _ => "The key records couldn't be verified.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Alone(Arc<DeviceKeys>, TrustChain, watch::Sender<u64>);

    impl TrustView for Alone {
        fn device_keys(&self) -> Arc<DeviceKeys> {
            self.0.clone()
        }
        fn chain(&self) -> TrustChain {
            self.1.clone()
        }
        fn changes(&self) -> watch::Receiver<u64> {
            self.2.subscribe()
        }
    }

    struct Offline;

    #[async_trait::async_trait]
    impl E2eEdge for Offline {
        async fn fetch(&self) -> Result<E2eSnapshot, String> {
            Err("offline".into())
        }
        async fn post_key(&self, _: u32, _: &AkRecord, _: &[KeyEnvelope]) -> Result<Swap, String> {
            Err("offline".into())
        }
        async fn put_envelopes(&self, _: &[KeyEnvelope]) -> Result<(), String> {
            Err("offline".into())
        }
        async fn put_recovery(
            &self,
            _: u32,
            _: &RecoveryRecord,
            _: &[KeyEnvelope],
        ) -> Result<Swap, String> {
            Err("offline".into())
        }
        async fn put_policy(&self, _: u32, _: &PolicyRecord) -> Result<Swap, String> {
            Err("offline".into())
        }
        async fn post_stub(&self, _: &str, _: &[u8], _: &[u8]) -> Result<(), String> {
            Err("offline".into())
        }
    }

    fn open(root: &Path) -> Keyring {
        let keys = DeviceKeys::generate("dev-a");
        let chain = TrustChain::genesis(&keys, "dev-a", 1).unwrap();
        let trust = Alone(Arc::new(keys), chain, watch::channel(0).0);
        let keyring = Keyring::open(root, "user-1", Arc::new(trust), Arc::new(Offline)).unwrap();
        lock(&keyring.inner.state)
            .ring
            .insert(AccountKey::from_bytes(1, [3; 32]));
        keyring
    }

    #[test]
    fn seen_row_keys_and_seal_counts_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let keyring = open(dir.path());
        let first = keyring.mint_converting("chats", "c1").unwrap();
        assert_eq!(first.state, RowState::Converting);
        assert_eq!(first.since, None);
        let second = keyring.rekey_row_now("chats", "c1", &first).unwrap();
        assert_eq!(second.keys.len(), 2, "a fresh key under the same version");
        let write = second.keys[1].id;
        assert_eq!(keyring.note_seals(write, 5), 5);
        assert_eq!(keyring.note_seals(write, 2), 7);
        keyring.flush_rows();
        drop(keyring);

        let keyring = open(dir.path());
        // A stale row (only the first key) still reads and writes with
        // both: the second was seen before the restart.
        let (read, write_key) = keyring.row_keys("chats", "c1", &first);
        assert_eq!(read.len(), 2);
        assert_eq!(write_key.map(|k| k.id()), Some(write));
        assert_eq!(keyring.note_seals(write, 0), 7);
        assert!(!keyring.seal_budget_spent(7));
        keyring.set_rekey_after_for_tests(7);
        assert!(keyring.seal_budget_spent(7));
        keyring.forget();
        assert!(!dir.path().join("trust/user-1/e2e-rows.json").exists());
    }

    struct MutableTrust {
        keys: Arc<DeviceKeys>,
        chain: Mutex<TrustChain>,
        changes: watch::Sender<u64>,
    }

    impl TrustView for MutableTrust {
        fn device_keys(&self) -> Arc<DeviceKeys> {
            self.keys.clone()
        }
        fn chain(&self) -> TrustChain {
            lock(&self.chain).clone()
        }
        fn changes(&self) -> watch::Receiver<u64> {
            self.changes.subscribe()
        }
    }

    struct CountingE2eEdge {
        fetches: std::sync::atomic::AtomicUsize,
        rev: std::sync::atomic::AtomicU64,
        fail: std::sync::atomic::AtomicBool,
    }

    impl CountingE2eEdge {
        fn new(rev: u64) -> Arc<Self> {
            Arc::new(Self {
                fetches: std::sync::atomic::AtomicUsize::new(0),
                rev: std::sync::atomic::AtomicU64::new(rev),
                fail: std::sync::atomic::AtomicBool::new(false),
            })
        }

        fn fetches(&self) -> usize {
            self.fetches.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl E2eEdge for CountingE2eEdge {
        async fn fetch(&self) -> Result<E2eSnapshot, String> {
            self.fetches
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("offline".into());
            }
            Ok(E2eSnapshot {
                rev: Some(self.rev.load(std::sync::atomic::Ordering::SeqCst)),
                new_chats: Switch::Manual,
                ..E2eSnapshot::default()
            })
        }
        async fn post_key(&self, _: u32, _: &AkRecord, _: &[KeyEnvelope]) -> Result<Swap, String> {
            Ok(Swap::Done)
        }
        async fn put_envelopes(&self, _: &[KeyEnvelope]) -> Result<(), String> {
            Ok(())
        }
        async fn put_recovery(
            &self,
            _: u32,
            _: &RecoveryRecord,
            _: &[KeyEnvelope],
        ) -> Result<Swap, String> {
            Ok(Swap::Done)
        }
        async fn put_policy(&self, _: u32, _: &PolicyRecord) -> Result<Swap, String> {
            Ok(Swap::Done)
        }
        async fn post_stub(&self, _: &str, _: &[u8], _: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    fn head(rev: u64) -> cypher_sync::E2eHead {
        cypher_sync::E2eHead {
            keys: 1,
            recovery_rev: 1,
            policy_rev: 1,
            rev,
        }
    }

    /// T2: once synced, matching `RegistryE2e::Head` skips `GET /trust/e2e`
    /// (including across registry reconnects!) and stretches cadence to 60 min;
    /// a moved rev syncs immediately; a legacy server without `e2e` keeps 5 min.
    #[tokio::test(start_paused = true)]
    async fn e2e_head_pushes_pace_keyring_and_skip_unchanged_reconnects() {
        let dir = tempfile::tempdir().unwrap();
        let keys = Arc::new(DeviceKeys::generate("dev-a"));
        let chain = TrustChain::genesis(&keys, "dev-a", 1).unwrap();
        let trust = Arc::new(MutableTrust {
            keys: keys.clone(),
            chain: Mutex::new(chain),
            changes: watch::channel(0).0,
        });
        let edge = CountingE2eEdge::new(4);
        let keyring = Keyring::open(dir.path(), "user-1", trust.clone(), edge.clone()).unwrap();
        keyring.spawn_sync();
        settle().await;
        assert_eq!(edge.fetches(), 1, "initial startup sync runs once");

        // Registry joins and carries matching rev=4: no fetch, cadence becomes 60 min.
        keyring.registry_signal(RegistryE2e::Joined);
        keyring.registry_signal(RegistryE2e::Head(head(4)));
        settle().await;
        assert_eq!(edge.fetches(), 1, "matching head does not re-fetch");

        // Reconnect with the same rev=4: still zero extra GET /trust/e2e!
        tokio::time::advance(Duration::from_secs(10 * 60)).await;
        settle().await;
        keyring.registry_signal(RegistryE2e::Left);
        settle().await;
        keyring.registry_signal(RegistryE2e::Joined);
        keyring.registry_signal(RegistryE2e::Head(head(4)));
        settle().await;
        assert_eq!(edge.fetches(), 1, "unchanged reconnect must not fetch");

        // Routine no-op trust notify (chain unchanged) must not fetch either.
        trust.changes.send_modify(|n| *n += 1);
        settle().await;
        assert_eq!(edge.fetches(), 1, "no-op trust tick does not fetch");

        // Advance almost to E2E_SAFETY (60m): still 1 fetch; crossing 60m does 1 safety fetch.
        tokio::time::advance(E2E_SAFETY - Duration::from_secs(10 * 60 + 5)).await;
        settle().await;
        assert_eq!(edge.fetches(), 1);
        tokio::time::advance(Duration::from_secs(10)).await;
        settle().await;
        assert_eq!(edge.fetches(), 2, "60 min safety poll fires once");

        // Head moves to rev=5: immediate fetch!
        edge.rev.store(5, std::sync::atomic::Ordering::SeqCst);
        keyring.registry_signal(RegistryE2e::Head(head(5)));
        settle().await;
        assert_eq!(edge.fetches(), 3, "moved rev fetches immediately");

        // Real trust chain growth triggers immediate fetch even without an E2E head move.
        {
            let mut chain = lock(&trust.chain);
            let peer = DeviceKeys::generate("dev-b");
            let add = chain.propose_add(&keys, peer.public("dev-b"), 2).unwrap();
            chain.append(add).unwrap();
        }
        trust.changes.send_modify(|n| *n += 1);
        settle().await;
        assert_eq!(edge.fetches(), 4, "real chain change wakes keyring");

        // Legacy server (Joined without Head) or disconnect falls back to 5 min RESYNC.
        keyring.registry_signal(RegistryE2e::Left);
        keyring.registry_signal(RegistryE2e::Joined);
        settle().await;
        // A chain-piggybacked matching head while not carried must NOT switch to 60 min!
        keyring.registry_signal(RegistryE2e::ChainHead(head(5)));
        settle().await;
        assert_eq!(edge.fetches(), 4, "matching chain head does not fetch");
        tokio::time::advance(RESYNC + Duration::from_secs(1)).await;
        settle().await;
        assert_eq!(
            edge.fetches(),
            5,
            "legacy/un-carried session keeps 5 min fallback cadence"
        );

        // A moved chain-piggybacked head wakes immediately even while disconnected.
        edge.rev.store(6, std::sync::atomic::Ordering::SeqCst);
        keyring.registry_signal(RegistryE2e::ChainHead(head(6)));
        settle().await;
        assert_eq!(edge.fetches(), 6, "moved chain-piggybacked head wakes");

        // Failure backoff (5s -> 10s -> ... -> 300s) stays intact.
        edge.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        keyring.registry_signal(RegistryE2e::Head(head(7)));
        settle().await;
        assert_eq!(edge.fetches(), 7);
        tokio::time::advance(Duration::from_secs(9)).await;
        settle().await;
        assert_eq!(edge.fetches(), 7, "waiting out 10s failure backoff");
        tokio::time::advance(Duration::from_secs(2)).await;
        settle().await;
        assert_eq!(edge.fetches(), 8, "retried after failure backoff");

        keyring.shutdown();
    }
}
