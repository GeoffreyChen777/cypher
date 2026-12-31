//! Presence: the 15s heartbeat overlay on device rows, the deaf-socket
//! tripwire, and the relay-status probe that double-checks stale peers.

use super::*;

/// A presence heartbeat younger than this marks the device alive in legacy
/// mode (3 missed 15s beats = offline). Also the "peer is reachable" signal
/// that clears the peer-dial cooldown.
pub(super) const PRESENCE_FRESH_MS: i64 = 45_000;
/// Connection-derived presence safety TTL when `conn_presence` is active and
/// no legacy peers are connected (W3-5: 120s safety beats, immediate offline
/// on `presence_gone`, 180s fallback safety ceiling).
pub(super) const CONN_PRESENCE_FRESH_MS: i64 = 180_000;
/// Relaxed periodic presence beat interval when `conn_presence` is active,
/// no legacy peers are connected, and no active foreground chat lease needs
/// renewal within `ACTIVITY_LEASE_MS` (45s).
pub(super) const CONN_PRESENCE_INTERVAL_MS: u64 = 120_000;
/// Clamp threshold for `device.last_seen_at` when a peer disconnects via
/// `presence_gone`: strictly past the desktop UI's 70s online window so a
/// recently-booted peer flips offline immediately on disconnect.
const GONE_UI_CLAMP_MS: i64 = 75_000;
/// Relay-status probe cadence. Presence heartbeats ride the registry room, so
/// any registry pathology (or our own room connection being down) silently
/// starves them — and every device looks offline while its relay works fine.
/// Before believing "offline", ask the device's DeviceRoom
/// (`GET /device/{id}/status` → `hostConnected`), which tracks the host socket
/// authoritatively and shares no machinery with the registry room. Probes only
/// run for devices whose heartbeat is stale, so the steady state (healthy
/// room, fresh beats) sends no extra traffic.
pub(super) const RELAY_PROBE_INTERVAL_MS: u64 = 30_000;
/// Per-request timeout for a relay-status probe.
const RELAY_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Ceiling on the negative-cache delay for a peer that keeps answering
/// `hostConnected=false` when offline for less than 24 hours (D2).
pub(super) const RELAY_PROBE_BACKOFF_CAP: std::time::Duration =
    std::time::Duration::from_secs(1_800);
/// Offline backoff cap for peers offline between 24 hours and 7 days (D2).
pub(super) const RELAY_PROBE_BACKOFF_CAP_DAY: std::time::Duration =
    std::time::Duration::from_secs(7_200);
/// Offline backoff cap for peers offline 7 days or longer (D2).
pub(super) const RELAY_PROBE_BACKOFF_CAP_WEEK: std::time::Duration =
    std::time::Duration::from_secs(21_600);

pub(super) const OFFLINE_TIER_HOUR_MS: i64 = 60 * 60 * 1_000;
pub(super) const OFFLINE_TIER_DAY_MS: i64 = 24 * OFFLINE_TIER_HOUR_MS;
pub(super) const OFFLINE_TIER_WEEK_MS: i64 = 7 * OFFLINE_TIER_DAY_MS;

/// Age-tiered offline backoff cap (D2):
/// `< 24h` → 30 min, `24h .. 7d` → 2 h, `>= 7d` → 6 h.
pub(super) fn offline_backoff_cap(offline_age_ms: i64) -> std::time::Duration {
    if offline_age_ms >= OFFLINE_TIER_WEEK_MS {
        RELAY_PROBE_BACKOFF_CAP_WEEK
    } else if offline_age_ms >= OFFLINE_TIER_DAY_MS {
        RELAY_PROBE_BACKOFF_CAP_DAY
    } else {
        RELAY_PROBE_BACKOFF_CAP
    }
}

/// Which backed-off peers an expedite wake may pull forward (D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExpediteScope {
    /// Window focus (`WorkspaceHost::probe`): only peers last verified alive
    /// or offline for less than 1 hour.
    RecentOnly,
    /// System wake or registry reconnect: peers last verified alive or offline
    /// for less than 24 hours.
    RecentDay,
}

impl ExpediteScope {
    fn max_offline_ms(self) -> i64 {
        match self {
            Self::RecentOnly => OFFLINE_TIER_HOUR_MS,
            Self::RecentDay => OFFLINE_TIER_DAY_MS,
        }
    }

    pub(super) fn includes(self, retry: &RelayProbeRetry, wall_now: i64) -> bool {
        retry.verified_at.is_some()
            || retry
                .offline_since
                .is_none_or(|since| wall_now.saturating_sub(since) < self.max_offline_ms())
    }
}

/// Minimum spacing between honored probe resets (foreground retry, system
/// wake, registry reconnect). Window activation alone fires a reset many
/// times an hour; each one used to clear every backoff, re-probing all stale
/// peers on the spot and restarting their ladders at 30s — which kept two
/// device rooms at ~900 `/status` requests a day each.
const RELAY_PROBE_RESET_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);

/// Ceiling for re-verifying a device that keeps answering `hostConnected=true`.
/// Lower than the offline cap: a live device is worth checking on more often
/// than one already known to be away.
pub(super) const RELAY_PROBE_ALIVE_CAP: std::time::Duration = std::time::Duration::from_secs(300);

/// Only an explicit hostConnected=false earns negative-cache backoff. Network
/// failures are not evidence that a device is offline. This is runtime-local;
/// no presence rows or synchronization protocol change is needed.
pub(super) struct RelayProbeRetry {
    pub(super) delay: std::time::Duration,
    pub(super) retry_at: tokio::time::Instant,
    /// Set when this entry came from a probe that answered `hostConnected=true`,
    /// to the presence timestamp that probe stamped.
    ///
    /// A successful probe refreshes `presence_seen` itself, so without this the
    /// candidate filter would read back our own stamp, mistake it for a genuine
    /// heartbeat, and drop the very backoff we just set — leaving a healthy but
    /// presence-quiet device polled forever at the sweep interval.
    pub(super) verified_at: Option<i64>,
    /// Wall-clock ms when this peer went offline (seeded from `device.last_seen_at`
    /// or `presence_seen` if present, else the first offline answer; D2).
    pub(super) offline_since: Option<i64>,
}

impl RelayProbeRetry {
    pub(super) fn offline(
        previous: Option<&Self>,
        now: tokio::time::Instant,
        wall_now: i64,
        last_seen_ms: Option<i64>,
    ) -> Self {
        let prev_offline = previous.filter(|retry| retry.verified_at.is_none());
        let offline_since = prev_offline
            .and_then(|retry| retry.offline_since)
            .or(last_seen_ms)
            .unwrap_or(wall_now)
            .min(wall_now);
        let cap = offline_backoff_cap(wall_now.saturating_sub(offline_since));
        let delay = prev_offline
            .map(|retry| (retry.delay * 2).min(cap))
            .unwrap_or_else(|| std::time::Duration::from_millis(RELAY_PROBE_INTERVAL_MS).min(cap));
        Self {
            delay,
            retry_at: now + delay,
            verified_at: None,
            offline_since: Some(offline_since),
        }
    }

    /// Back off re-verifying a device that answered "alive".
    ///
    /// A successful probe grants only `PRESENCE_FRESH_MS` (45s) of freshness
    /// while the sweep runs every 30s, so before this a device that was alive
    /// but whose presence beat never reached us was re-probed about once a
    /// minute, indefinitely — measured at 71 Durable Object requests/hour in
    /// production, the largest remaining HTTP source after the activity
    /// heartbeat moved onto the presence frame.
    ///
    /// Backing off is safe because this is only ever the FALLBACK path: when
    /// presence works, a real beat clears the entry the moment it arrives and
    /// nothing is probed at all. A registry reconnect, foreground retry and
    /// system wake re-probe it early (rate-limited). The cap bounds only how long a badge may keep
    /// showing "online" for a device that went away while its presence channel
    /// was already broken.
    pub(super) fn alive(previous: Option<&Self>, now: tokio::time::Instant, stamped: i64) -> Self {
        let delay = previous
            .and_then(|retry| retry.verified_at.map(|_| retry.delay))
            .map(|delay| (delay * 2).min(RELAY_PROBE_ALIVE_CAP))
            .unwrap_or(std::time::Duration::from_millis(RELAY_PROBE_INTERVAL_MS));
        Self {
            delay,
            retry_at: now + delay,
            verified_at: Some(stamped),
            offline_since: None,
        }
    }
}

/// Deaf-socket escalation: live peer presence dark this long after the
/// tripwire probe → redial on a fresh socket (see `check_presence_deafness`).
const PRESENCE_DEAF_REDIAL_MS: i64 = 60_000;

/// State for the presence deafness tripwire. Presence heartbeats ride the
/// SAME socket and the same DO broadcast fan-out as row updates, so "peers I
/// was seeing live via this room all went dark at once" is a *delivery*
/// signal, and it is bounded (~45-60s) at zero server cost — every device
/// already heartbeats each 15s. The monotonic seen-cache and the relay
/// status probe deliberately keep devices *fresh-looking* through other
/// paths; they must never feed this tripwire (they'd mask exactly the
/// failure it exists to catch).
#[derive(Default)]
pub(super) struct PresenceWatch {
    /// Armed once at least one OTHER device has been seen live via the
    /// room's presence map this session.
    armed: bool,
    /// Epoch ms when live peers first all went dark (0 = not dark).
    dark_since_ms: i64,
    /// The cheap first response (probe) already fired.
    probed: bool,
}

impl WorkspaceHostInner {
    /// True while connected to a Wave 3 registry room with `conn_presence`
    /// negotiated and no legacy peers connected.
    pub(super) fn presence_relaxed(&self) -> bool {
        lock(&self.room)
            .as_ref()
            .is_some_and(|room| room.presence_mode().is_relaxed())
    }

    /// Active peer freshness window: 180s in relaxed `conn_presence` mode,
    /// 45s in legacy mode or while disconnected.
    pub(super) fn presence_fresh_ms(&self) -> i64 {
        if self.presence_relaxed() {
            CONN_PRESENCE_FRESH_MS
        } else {
            PRESENCE_FRESH_MS
        }
    }

    /// Record an authoritative `presence_gone` disconnect for `device_id`
    /// (W3-5): drop cached freshness immediately and disarm the deaf-socket
    /// tripwire if all live peers left cleanly.
    pub(super) fn mark_peer_gone(&self, device_id: &str, at: i64) {
        lock(&self.presence_seen).remove(device_id);
        lock(&self.presence_gone).insert(device_id.to_string(), at);
        lock(&self.presence_alive).remove(device_id);
        let no_live_peers = lock(&self.room)
            .as_ref()
            .is_some_and(|room| room.presence().is_empty());
        if no_live_peers {
            // Receiving `presence_gone` itself proves the room socket is
            // delivering frames cleanly — disarm so a clean peer leave does
            // not fire the deaf-socket probe/redial tripwire.
            let mut watch = lock(&self.presence_watch);
            watch.armed = false;
            watch.dark_since_ms = 0;
            watch.probed = false;
        }
    }

    /// Fold presence heartbeats into the device rows' `lastSeenAt` before
    /// publishing. The row is written on boot/shutdown ONLY (server-state
    /// hygiene), so without this overlay every device looks offline ~70s after
    /// its boot — and a genuinely dead host is indistinguishable from slow
    /// sync. A peer whose heartbeats resume also fires the peer-alive hook
    /// (dial-cooldown reset), once per return.
    pub(super) fn overlay_presence(&self, devices: &mut [Device]) {
        let mut alive_peers: Vec<String> = Vec::new();
        {
            // No live room handle is NOT "everyone is offline": the cache (fed
            // by past heartbeats and the relay-status probe) still overlays —
            // a dead registry room must never fake an offline badge for
            // devices whose relay connection is fine.
            let room = lock(&self.room);
            let relaxed = room
                .as_ref()
                .is_some_and(|room| room.presence_mode().is_relaxed());
            let fresh_ms = if relaxed {
                CONN_PRESENCE_FRESH_MS
            } else {
                PRESENCE_FRESH_MS
            };
            let live_map = room
                .as_ref()
                .map(|room| room.presence())
                .unwrap_or_default();
            let room_gone = room
                .as_ref()
                .map(|room| room.gone_peers())
                .unwrap_or_default();
            let mut seen = lock(&self.presence_seen);
            let mut gone = lock(&self.presence_gone);
            let now = now_ms();
            let mut live_fresh_peers = 0usize;
            for device in devices.iter_mut() {
                // RegistryClient intentionally exposes REMOTE presence only.
                // The local engine being able to publish this view is itself
                // authoritative proof that its own device is online.
                if device.id == self.config.device_id {
                    device.last_seen_at = chrono::DateTime::<Utc>::from_timestamp_millis(now);
                    continue;
                }
                let live = live_map.get(&device.id).copied();
                if live.is_some() {
                    gone.remove(&device.id);
                } else if room_gone.contains_key(&device.id) || gone.contains_key(&device.id) {
                    // Explicit disconnect via `presence_gone`: offline right
                    // away, even if the device's boot-time `lastSeenAt` row
                    // would still fall inside the UI's 70s online window.
                    seen.remove(&device.id);
                    if let Some(clamped) =
                        chrono::DateTime::<Utc>::from_timestamp_millis(now - GONE_UI_CLAMP_MS)
                        && device.last_seen_at.is_some_and(|prev| prev > clamped)
                    {
                        device.last_seen_at = Some(clamped);
                    }
                    continue;
                }
                // Freshest of the live presence entry and the cache: the room
                // map's TTL (and its empty state right after a rejoin) must not
                // erase freshness this engine already witnessed — the device is
                // offline only once heartbeats genuinely stop arriving for the
                // active freshness window (or `presence_gone` arrives).
                if live.is_some_and(|ms| now.saturating_sub(ms) < fresh_ms) {
                    live_fresh_peers += 1;
                }
                let cached = seen.get(&device.id).copied();
                let Some(ms) = live.into_iter().chain(cached).max() else {
                    continue;
                };
                seen.insert(device.id.clone(), ms);
                let is_fresh = now.saturating_sub(ms) < fresh_ms;
                // Under relaxed `conn_presence` (120s safety beats, 180s TTL),
                // stamp `now` on the in-memory Device overlay while the peer is
                // live so downstream UIs using a 70s `last_seen_at` threshold
                // keep showing the peer online between 120s beats.
                let overlay_ms = if relaxed && is_fresh { now } else { ms };
                if let Some(at) = chrono::DateTime::<Utc>::from_timestamp_millis(overlay_ms)
                    && device.last_seen_at.is_none_or(|prev| prev < at)
                {
                    device.last_seen_at = Some(at);
                }
                if is_fresh {
                    alive_peers.push(device.id.clone());
                }
            }
            if let Some(room) = room.as_ref() {
                self.check_presence_deafness(room, live_fresh_peers, now);
            }
        }
        // The peers that came back: alive now, not at the last overlay. The
        // hook clears their dial cooldown so the next call dials at once.
        // Firing it for every alive peer on every overlay (each registry
        // change runs one) cleared the cooldown of a peer that was alive but
        // not reachable every few seconds, so its backoff never held and it
        // was dialed at full cadence for as long as anything asked.
        let came_back: Vec<String> = {
            let mut alive = lock(&self.presence_alive);
            let came_back = alive_peers
                .iter()
                .filter(|id| !alive.contains(*id))
                .cloned()
                .collect();
            *alive = alive_peers.iter().cloned().collect();
            came_back
        };
        if alive_peers.is_empty() {
            return;
        }
        {
            let mut backoff = lock(&self.relay_probe_backoff);
            for id in &alive_peers {
                backoff.remove(id);
            }
        }
        let hook = lock(&self.peer_alive).clone();
        if let Some(hook) = hook {
            for id in &came_back {
                hook(id);
            }
        }
    }

    /// The deaf-socket tripwire (see [`PresenceWatch`]). LIVE presence
    /// freshness only — never the seen-cache or relay probe. Escalation
    /// ladder: first all-dark observation → deadline-checked probe (free on a
    /// healthy room); still dark [`PRESENCE_DEAF_REDIAL_MS`] later → fresh-
    /// socket redial (the only cure when the server→client path drops even
    /// probe answers). Disarms after the redial and re-arms when a peer is
    /// next seen live, so a genuinely-offline fleet costs one probe + one
    /// redial, ever.
    fn check_presence_deafness(&self, room: &RegistryClient, live_fresh_peers: usize, now: i64) {
        let mut watch = lock(&self.presence_watch);
        if live_fresh_peers > 0 {
            watch.armed = true;
            watch.dark_since_ms = 0;
            watch.probed = false;
            return;
        }
        if !watch.armed {
            return;
        }
        if watch.dark_since_ms == 0 {
            watch.dark_since_ms = now;
        }
        if !watch.probed {
            tracing::info!(
                "all live peer presence went dark; probing registry room (deaf-socket tripwire)"
            );
            room.probe();
            watch.probed = true;
        } else if now.saturating_sub(watch.dark_since_ms) > PRESENCE_DEAF_REDIAL_MS {
            tracing::warn!(
                dark_ms = now.saturating_sub(watch.dark_since_ms),
                "peer presence still dark after probe; requesting registry room redial"
            );
            room.redial();
            watch.armed = false;
            watch.dark_since_ms = 0;
            watch.probed = false;
        }
    }
}

impl WorkspaceHostInner {
    /// Deliver the viewport's pending activity on the registry socket now, as
    /// an extra presence beat. `false` when there is no live socket to carry
    /// it, which is the caller's cue to spend an HTTP request instead.
    pub(super) fn beat_activity_now(&self) -> bool {
        let Some(edge) = self.config.edge.as_ref() else {
            return false;
        };
        let Some(activity) = edge.viewport_activity.pending() else {
            return false;
        };
        let sent = lock(&self.room)
            .as_ref()
            .is_some_and(|room| room.beat_with_activity_now(now_ms(), activity.clone()));
        if sent {
            edge.viewport_activity.mark_sent(&activity);
            *lock(&self.last_presence_beat) = Some(tokio::time::Instant::now());
        }
        sent
    }

    /// Send a presence beat immediately (connect, reconnect, or `legacyPeers`
    /// flipping `false -> true`). When `force_activity` is true (fresh socket
    /// connect), carries any pending viewport activity even if its sequence was
    /// already sent on a previous socket so Edge's new WS attachment gets it.
    pub(super) fn presence_tick_now(&self, force_activity: bool) {
        let Some(room) = lock(&self.room).clone() else {
            return;
        };
        self.send_presence_beat(&room, tokio::time::Instant::now(), force_activity);
    }

    /// Periodic 15s presence scheduler driven by `workspace_task`:
    /// - Legacy mode (`!conn_presence` or `legacy_peers == true`): sends a beat
    ///   every 15s (exact pre-Wave-3 cadence).
    /// - Relaxed `conn_presence` mode (`conn_presence && !legacy_peers`):
    ///   - While desktop has an unsent foreground chat activity refresh
    ///     (`foreground == true && chatId.is_some()`), sends on the 15s tick so
    ///     Edge's 45s `ACTIVITY_LEASE_MS` stays renewed (3x safety margin, 0
    ///     SQLite writes via W3-1 WS attachment).
    ///   - When idle, backgrounded, off a chat, or headless, relaxes periodic
    ///     beats to 120s (`CONN_PRESENCE_INTERVAL_MS`).
    ///
    /// Returns `true` iff a presence frame was queued to the room.
    pub(super) fn periodic_presence_tick(&self, now: tokio::time::Instant) -> bool {
        let Some(room) = lock(&self.room).clone() else {
            return false;
        };
        if !room.stats().connected {
            return false;
        }
        let relaxed = room.presence_mode().is_relaxed();
        if !relaxed {
            self.send_presence_beat(&room, now, true);
            return true;
        }
        let has_unsent_fg = self
            .config
            .edge
            .as_ref()
            .is_some_and(|edge| edge.viewport_activity.has_unsent_foreground_activity());
        if has_unsent_fg {
            self.send_presence_beat(&room, now, false);
            return true;
        }
        let due = lock(&self.last_presence_beat).is_none_or(|last| {
            now.saturating_duration_since(last)
                >= std::time::Duration::from_millis(CONN_PRESENCE_INTERVAL_MS)
        });
        if !due {
            return false;
        }
        self.send_presence_beat(&room, now, false);
        true
    }

    fn send_presence_beat(
        &self,
        room: &RegistryClient,
        now: tokio::time::Instant,
        force_activity: bool,
    ) {
        let pending = self
            .config
            .edge
            .as_ref()
            .and_then(|edge| edge.viewport_activity.pending_for_beat(force_activity));
        match pending {
            Some(activity) => {
                room.set_presence_with_activity(now_ms(), activity.clone());
                if let Some(edge) = self.config.edge.as_ref() {
                    edge.viewport_activity.mark_sent(&activity);
                }
            }
            None => room.set_presence(now_ms()),
        }
        *lock(&self.last_presence_beat) = Some(now);
    }
}

/// Background task: relay-verified presence. Every [`RELAY_PROBE_INTERVAL_MS`],
/// for each known device whose merged heartbeat freshness has gone stale, ask
/// its DeviceRoom whether the host socket is live (`/device/{id}/status`); a
/// positive answer refreshes the presence cache so the overlay keeps the badge
/// online. The DeviceRoom shares no machinery with the registry room, so a
/// false "offline" now requires BOTH independent paths to be down — at which
/// point the device is, for every purpose the app has, genuinely offline.
/// Steady state (healthy room, fresh heartbeats) probes nothing. Repeated
/// answers back off ([`RELAY_PROBE_BACKOFF_CAP`] offline,
/// [`RELAY_PROBE_ALIVE_CAP`] alive; checked on the 30s sweep). Foreground
/// retry, system wake, and a registry reconnect make every peer due at once,
/// at most every [`RELAY_PROBE_RESET_MIN_INTERVAL`], without restarting its
/// backoff ladder.
pub(super) async fn relay_probe_task(weak: Weak<WorkspaceHostInner>) {
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(RELAY_PROBE_INTERVAL_MS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await; // consume the immediate first tick
    let client = reqwest::Client::new();
    let mut system_wake = cypher_net::wake::subscribe();
    let Some(probe_wake) = weak.upgrade().map(|inner| inner.relay_probe_wake.clone()) else {
        return;
    };
    let mut last_reset: Option<tokio::time::Instant> = None;
    loop {
        let scope = tokio::select! {
            _ = tick.tick() => None,
            _ = probe_wake.notified() => {
                weak.upgrade()
                    .and_then(|inner| lock(&inner.relay_probe_wake_scope).take())
                    .or(Some(ExpediteScope::RecentOnly))
            }
            _ = system_wake.recv() => Some(ExpediteScope::RecentDay),
        };
        let Some(inner) = weak.upgrade() else { return };
        let Some(edge) = inner.config.edge.clone() else {
            return;
        };
        let now = tokio::time::Instant::now();
        if let Some(scope) = scope
            && last_reset.is_none_or(|at| now.duration_since(at) >= RELAY_PROBE_RESET_MIN_INTERVAL)
        {
            last_reset = Some(now);
            inner.expedite_relay_probes(now, scope);
        }
        let stale = inner.relay_probe_candidates(now);
        drop(inner);
        if stale.is_empty() {
            continue;
        }
        let Some(bearer) = edge.bearer().await else {
            continue; // signed out
        };
        let mut refreshed = false;
        for device_id in stale {
            let url = format!(
                "{}/device/{}/status",
                edge.url.trim_end_matches('/'),
                device_id
            );
            let attempted_at = tokio::time::Instant::now();
            let response = client
                .get(&url)
                .bearer_auth(&bearer)
                .timeout(RELAY_PROBE_TIMEOUT)
                .send()
                .await;
            let Ok(response) = response else { continue };
            let status = response.status();
            let body = if status.is_success() {
                response.json::<serde_json::Value>().await.ok()
            } else {
                None
            };
            let connected = relay_probe_answer(status, body.as_ref());
            let Some(inner) = weak.upgrade() else { return };
            refreshed |= inner.record_relay_probe(&device_id, connected, attempted_at);
        }
        if refreshed && let Some(inner) = weak.upgrade() {
            inner.publish();
        }
    }
}

/// What a `/device/{id}/status` response says about the peer's relay host:
/// `Some(true)` live, `Some(false)` authoritatively not, `None` inconclusive.
///
/// Only an authoritative "not" earns offline backoff. Network failures, 5xx and
/// unparsable bodies stay inconclusive, because they are not evidence about
/// the peer. But two statuses are answers, not failures: 404 means the room has
/// never had an owner, i.e. no host has ever joined it, and 403 means it
/// belongs to someone else. Neither can change by asking again in 30 seconds.
/// Treating them as inconclusive once kept three engines re-probing an
/// unhosted device every sweep, forever -- ~350 billable Durable Object
/// requests an hour, measured in production, and the largest line on the bill
/// once the activity heartbeat moved onto the presence frame. A peer that later
/// starts hosting is not delayed by this: its first presence beat clears the
/// backoff at once.
pub(super) fn relay_probe_answer(
    status: reqwest::StatusCode,
    body: Option<&serde_json::Value>,
) -> Option<bool> {
    if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::FORBIDDEN {
        return Some(false);
    }
    if !status.is_success() {
        return None;
    }
    body?
        .get("hostConnected")
        .and_then(serde_json::Value::as_bool)
}

impl WorkspaceHostInner {
    pub(super) fn relay_probe_candidates(&self, now: tokio::time::Instant) -> Vec<String> {
        let Ok(devices) = lock(&self.reg).read_devices() else {
            return Vec::new();
        };
        let fresh_ms = self.presence_fresh_ms();
        let seen = lock(&self.presence_seen);
        let mut backoff = lock(&self.relay_probe_backoff);
        let known: std::collections::HashSet<_> = devices.iter().map(|d| d.id.as_str()).collect();
        backoff.retain(|id, _| known.contains(id.as_str()));
        let wall_now = now_ms();
        devices
            .into_iter()
            .filter_map(|device| {
                if device.id == self.config.device_id {
                    return None;
                }
                if let Some(at) = seen.get(&device.id).copied()
                    && wall_now.saturating_sub(at) < fresh_ms
                {
                    // Only a genuine heartbeat clears the backoff. Freshness a
                    // probe granted itself must not erase that probe's own
                    // backoff, or the device is polled forever.
                    let self_granted = backoff
                        .get(&device.id)
                        .is_some_and(|retry| retry.verified_at == Some(at));
                    if !self_granted {
                        backoff.remove(&device.id);
                    }
                    return None;
                }
                backoff
                    .get(&device.id)
                    .is_none_or(|retry| now >= retry.retry_at)
                    .then_some(device.id)
            })
            .collect()
    }

    /// Wake the relay probe sweep with `scope` when at least one backed-off
    /// peer is eligible under that scope (D3). Coalesced wakes keep the wider
    /// scope (`RecentDay` dominates `RecentOnly`).
    pub(super) fn wake_relay_probe(&self, scope: ExpediteScope) {
        let wall_now = now_ms();
        let any_eligible = lock(&self.relay_probe_backoff)
            .values()
            .any(|retry| scope.includes(retry, wall_now));
        if !any_eligible {
            return;
        }
        {
            let mut slot = lock(&self.relay_probe_wake_scope);
            *slot = match (*slot, scope) {
                (Some(ExpediteScope::RecentDay), _) | (_, ExpediteScope::RecentDay) => {
                    Some(ExpediteScope::RecentDay)
                }
                _ => Some(ExpediteScope::RecentOnly),
            };
        }
        self.relay_probe_wake.notify_one();
    }

    /// Make eligible backed-off peers due now, keeping each peer's delay so
    /// another offline answer continues its ladder instead of restarting at
    /// 30s. Long-offline peers outside `scope` are left untouched (D3).
    pub(super) fn expedite_relay_probes(&self, now: tokio::time::Instant, scope: ExpediteScope) {
        self.expedite_relay_probes_at(now, now_ms(), scope);
    }

    pub(super) fn expedite_relay_probes_at(
        &self,
        now: tokio::time::Instant,
        wall_now: i64,
        scope: ExpediteScope,
    ) {
        for retry in lock(&self.relay_probe_backoff).values_mut() {
            if scope.includes(retry, wall_now) {
                retry.retry_at = retry.retry_at.min(now);
            }
        }
    }

    pub(super) fn record_relay_probe(
        &self,
        device: &str,
        connected: Option<bool>,
        now: tokio::time::Instant,
    ) -> bool {
        self.record_relay_probe_at(device, connected, now, now_ms())
    }

    pub(super) fn record_relay_probe_at(
        &self,
        device: &str,
        connected: Option<bool>,
        now: tokio::time::Instant,
        wall_now: i64,
    ) -> bool {
        let Some(connected) = connected else {
            return false;
        };
        // Read `device.last_seen_at` before taking `presence_seen` /
        // `relay_probe_backoff` to preserve lock order (`reg` first).
        let device_last_seen_ms = if connected {
            None
        } else {
            lock(&self.reg).read_devices().ok().and_then(|devices| {
                devices
                    .into_iter()
                    .find(|d| d.id == device)
                    .and_then(|d| d.last_seen_at)
                    .map(|at| at.timestamp_millis())
            })
        };
        let fresh_ms = self.presence_fresh_ms();
        let mut seen = lock(&self.presence_seen);
        let mut backoff = lock(&self.relay_probe_backoff);
        if connected {
            lock(&self.presence_gone).remove(device);
            seen.insert(device.to_string(), wall_now);
            // Keep an entry rather than clearing it: a device that answers
            // "alive" while its presence beat stays silent would otherwise be
            // re-probed every sweep forever.
            let retry = RelayProbeRetry::alive(backoff.get(device), now, wall_now);
            backoff.insert(device.to_string(), retry);
            tracing::debug!(device, "presence: relay-verified alive");
            return true;
        }
        // A fresh presence frame can race a negative HTTP response. Do not
        // re-arm an offline delay for a peer we have just observed alive.
        if !seen
            .get(device)
            .is_some_and(|at| wall_now.saturating_sub(*at) < fresh_ms)
        {
            let last_seen_ms = seen
                .get(device)
                .copied()
                .into_iter()
                .chain(device_last_seen_ms)
                .max();
            let retry = RelayProbeRetry::offline(backoff.get(device), now, wall_now, last_seen_ms);
            backoff.insert(device.to_string(), retry);
        }
        false
    }
}
