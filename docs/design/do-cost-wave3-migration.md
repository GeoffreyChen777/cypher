# Durable Object cost — Wave 3 migration & deprecation plan

How Wave 3 (`W3-1`–`W3-5` + `G2` Ops P0) cuts Durable Object SQLite/KV write amplification
and idle/streaming DO traffic without breaking shipped clients, why `PushDevice` and
`TrustRoom` stay independent DO namespaces, how mixed old/new fleets interoperate, and the
phased rollout and retirement checklist.

Related: [Durable Object cost](do-cost.md),
[Cloudflare billing and measurement](../operations/cloudflare-billing.md),
[chat2 sync](chat2-sync.md), [Registry sync](registry-sync.md),
[End-to-end encrypted chats](e2e-chats.md), [Notifications](notifications.md),
[Orphan sweep](../operations/orphan-sweep.md), and
[Cross-language mirrors](../../protocol/README.md).

## 1. Baseline & Wave 3 scope

Production Cloudflare DO analytics from 2026-12-24..2026-12-31 (after Wave 1 PR #91 and
Wave 2 PR #131 landed) showed that SQLite/KV write amplification had become the primary
scaling meter: **`RegistryRoom` (56.1%) + `ChatRoom` (42.2%) accounted for 98.3% of all
DO `rowsWritten`**, alongside steady 15 s idle `RegistryRoom` presence beats and per-2 s
durable `ChatRoom` pushes during agent streaming turns.

Wave 3 addresses both meters across Edge, Rust engine/desktop, iOS, and CI ops:

| Item | Target | Mechanism | Key files |
|---|---|---|---|
| **W3-1** | `RegistryRoom` viewport `activity` SQLite writes | Move ephemeral viewport activity leases out of `notify_kv` (`activity`, `target:*`) into per-WebSocket attachments (`SocketState.activity`, `SocketState.activityTargets`, bounded to `MAX_WS_TARGETS = 6` / `MAX_WS_ATTACHMENT_BYTES = 1800` B so DO hibernation preserves active foreground targets with **0 SQLite writes**) plus bounded in-memory fallback maps (`ephemeralActivities` cap 64, `ephemeralTargets` cap 256, 10 min retention) for HTTP callers. Read-only fallback to pre-Wave-3 `notify_kv` `target:*` rows; never writes new ones. | `apps/edge/src/notifications/notifications.ts`, `apps/edge/src/registry/registry-room.ts`, `apps/edge/test/workerd/activity-presence.workerd.test.ts`, `apps/edge/test/workerd/rows-optimization.workerd.test.ts` |
| **W3-2** | `RegistryRoom` & `ChatRoom` per-push meta/index writes | **RegistryRoom**: lazily seed in-memory `currentSeq = max(MAX(rows.seq), meta.seq, gcFloor)` so pushes incur 0 `meta:seq` writes; persist `meta:seq` only on 30-day tombstone GC and `/reset`. **ChatRoom** (`chat-log.ts`): lazily seed `headSeq` and `batchIds: Map<string, number>` so pushes incur 0 `meta:headSeq` writes and fresh rooms omit the `UNIQUE(batch_id)` autoindex on `rows` (1 `rowsWritten` per push instead of 3); lazily migrate legacy rooms (`DROP TABLE rows` + recreate without `UNIQUE`) when a checkpoint empties `rows`. | `apps/edge/src/registry/registry-room.ts`, `apps/edge/src/chat/chat-log.ts`, `apps/edge/src/chat/chat-room.ts`, `apps/edge/test/workerd/chat-log.workerd.test.ts`, `apps/edge/test/workerd/rows-optimization.workerd.test.ts` |
| **W3-3** | `PushDevice` per-send KV writes & list scans | Replace durable `delivery:*` KV storage (2 `put` + 1 `get` + 1 `list` up to 512 keys + cleanup `delete` per `/send`) with a bounded in-memory `deliveries` map (`MAX_DELIVERIES = 512`, `DELIVERY_TTL_MS = 24 h`, `DELIVERY_INFLIGHT_MS = 20 s`); APNs `apns-collapse-id` and the iOS seen-event cache cover rare cross-hibernation retries. Preserve strict cross-hibernation badge monotonicity inside `storage.transaction`: skip `tx.put("badge")` when `(scope, lease)` matches and `latest.badgeRevision >= incoming.badgeRevision`, and always persist whenever `badgeRevision` strictly advances (even with unchanged `badgeCount`). | `apps/edge/src/notifications/push-device.ts`, `apps/edge/test/workerd/rows-optimization.workerd.test.ts` |
| **W3-4** | `ChatRoom` streaming push amplification | Capability-gated (`hello.caps: ["ephemeral"]`) live streaming relay (`FRAME.stream = 0x0c`) and peer-visibility summaries (`FRAME.peers = 0x0d`). Hosts defer durable `FRAME.push` during active streaming when `ephemeral && (peers == 0 || allEphemeral)`: 0 wire frames at `peers == 0`, live `FRAME.stream` at `peers > 0 && allEphemeral` (0 SQLite writes on DO), bounded by a 30 s safety flush (`EPHEMERAL_FLUSH_DEFAULT`) and flushed durably on turn/input boundaries, eviction/shutdown, or legacy peer join. | `apps/edge/src/chat/{chat-frames,chat-room}.ts`, `protocol/vectors/chat-frames-v1.json`, `crates/doc/src/schema/segment_writer.rs`, `crates/sync/src/{chat_frames,chat_client}.rs`, `crates/sync/src/chat_client/{actor,cipher}.rs`, `crates/engine/src/host/{doc_host,chat2_host}.rs`, `crates/engine/src/host/doc_host/chat2_sync.rs`, `apps/ios/Cypher/Sync/{ChatFrames,ChatRoomClient,E2ERoom,RoomLedger,SessionStore}.swift` |
| **W3-5** | `RegistryRoom` 15 s idle presence beats | Capability-gated (`hello.caps: ["conn_presence"]`) connection-derived presence (`state.connPresence`, `state.legacyPeers`, `presence_gone`, `presence_mode`). When `connPresence && !legacyPeers`, idle/background/headless beats relax from **15 s → 120 s** and peer freshness TTL widens from **45 s → 180 s**, with immediate offline on `presence_gone` and immediate beat on connect or `legacyPeers` `false → true`. Active foreground desktop/iOS chat viewports continue renewing `activity` leases on the **15 s** tick (`< 45 s` `ACTIVITY_LEASE_MS`, 0 SQLite writes via W3-1). | `apps/edge/src/registry/registry-room.ts`, `crates/sync/src/registry/{frames,actor}.rs`, `crates/sync/src/registry.rs`, `crates/engine/src/host/viewport_activity.rs`, `crates/engine/src/host/workspace_host/{presence,sync}.rs`, `crates/engine/src/host/workspace_host.rs`, `apps/ios/Cypher/Sync/{RegistryClient,WorkspaceStore}.swift` |
| **G2 Ops P0** | Daily usage guard accuracy | Separate `monthly_budget` (`ok \| guarded \| fail`) and `daily_check` (`ok \| fail`) reporting; fractional UTC elapsed days (`compute_elapsed_days`) with an early-cycle linear projection guard (`--min-projection-days`, default `3.0` d, while actual usage ≥ `--fail-at` still fails); prefer read-only `CLOUDFLARE_OBSERVE_API_TOKEN`. | `scripts/ops/cf-usage.py`, `scripts/tests/test-cf-usage.py`, `.github/workflows/cf-usage-guard.yml` |

### Wire contracts

#### W3-4: `ChatRoom` `ephemeral` (`FRAME.stream = 0x0c`, `FRAME.peers = 0x0d`)

- **Negotiation**: Wave 3 clients send `FRAME.hello` (`0x01`) with `caps: ["ephemeral"]`.
  Only sockets that declared `"ephemeral"` receive `ephemeral: true`, `peers` (count of
  other distinct ready devices, reconstructed across DO hibernation via WebSocket
  attachments), and `allEphemeral` (true iff every other ready device also declared
  `"ephemeral"`, vacuously `true` when `peers == 0`) in `FRAME.state` (`0x02`), and
  subsequent `FRAME.peers` (`0x0d`, `{ allEphemeral, peers }`) updates on peer join/leave.
  Legacy sockets receive the exact pre-Wave-3 `state` header and **never** receive `0x0c`
  or `0x0d`.
- **Ephemeral relay (`FRAME.stream = 0x0c`)**: client→server `{}` + opaque delta payload;
  server→client `{ device }` + payload, relayed only to other ready `ephemeral` sockets
  with **0 SQLite writes**, 0 `backupDirty`, 0 `pushOutcomes`, and no `FRAME.ack`.
  Rejected with `FRAME.error` (`code: "bad_stream"`) when the sender lacks `"ephemeral"`,
  when the room is in `stub` mode, when payload is empty, or in `e2e1` rooms when the
  payload fails `checkHeader(payload, "row")` (`code: "too_large"` above `MAX_ROW_BYTES`).
- **`e2e1` AAD binding**: in `e2e1/{chatId}` rooms, `FRAME.stream` payloads are sealed as
  standard `"row"` envelopes (`kind = 0x01`) with fixed AAD `batch_id = "stream"`
  (`EPHEMERAL_STREAM_BATCH_ID` in `crates/sync/src/chat_client/cipher.rs`;
  `E2ERoomCipher.ephemeralStreamBatchId` on iOS) and sender `device`. This keeps Edge's
  envelope header check untouched while cryptographically domain-separating ephemeral
  deltas from UUID-keyed durable rows. On iOS, `openStream` decodes without incrementing
  `unreadableRows` because any dropped or undecodable ephemeral frame is superseded by the
  next durable row.
- **Client application & iOS `RoomHeal` exclusion**: `SegmentWriter` classifies commits
  with `LocalCommitKind` (`Eager`, `Streaming`, `Deferrable`) and `DocHost` orders
  updates and flushes through the chat2 local feed pump. Incoming `FRAME.stream` payloads
  apply idempotently to the live Loro doc (`ChatDocSink::apply_ephemeral` in Rust,
  `SessionStore.applyEphemeral` on iOS) **without** advancing the durable room `cursor` or
  triggering gap repair. On iOS, `SessionStore` tracks `ephemeralSpans` and excludes them
  from `RoomHeal` so live ephemeral ops are not mistaken for missing durable rows before
  the superseding durable `FRAME.push` lands.

#### W3-5: `RegistryRoom` `conn_presence` (`presence_gone`, `presence_mode`)

- **Negotiation**: Wave 3 clients include `"conn_presence"` in `hello.caps` (alongside
  `"trust"`, `"e2e1"`, `"notify"`). Only sockets declaring `"conn_presence"` receive
  `connPresence: true` and `legacyPeers: boolean` in `state`, `{ t: "presence_gone",
  device, at }` when a device's last ready socket disconnects, and `{ t: "presence_mode",
  legacyPeers }` when `legacyPeers` flips. Because shipped Rust and iOS registry clients
  redial on unknown `t` values, legacy sockets **never** receive `presence_gone` or
  `presence_mode`.
- **Hibernation reconstruction**: `RegistryRoom.presenceSnapshot(now)` merges in-memory
  `presence` with `ctx.getWebSockets()` attachments so connected `conn_presence` devices
  always appear live/fresh in `state.presence` and `GET /rows` even after DO hibernation.
- **Cadence split (15 s foreground activity vs 120 s idle beat)**:
  - When `connPresence == true && legacyPeers == false`:
    - Idle, background, off-chat, or headless clients relax periodic `presence` beats to
      **120 s** (`CONN_PRESENCE_INTERVAL_MS`) and widen remote peer freshness TTL to
      **180 s** (`CONN_PRESENCE_FRESH_MS`; iOS `180 s` vs `45 s` legacy fallback).
    - Receiving `presence_gone` marks the peer offline immediately (clamping desktop UI
      `last_seen_at` past the 70 s online window via `GONE_UI_CLAMP_MS = 75 s`) without
      waiting out the 180 s safety TTL, and disarms the deaf-socket tripwire if all live
      peers left cleanly.
    - While a desktop or iOS client is actively viewing a foreground chat
      (`foreground: true` with a non-empty `chatId`), it continues sending incrementing
      `activity` piggybacks on the **15 s** tick so Edge's 45 s `ACTIVITY_LEASE_MS` stays
      renewed (3× safety margin, **0 SQLite writes** via W3-1).
  - Whenever `connPresence == false` (older Edge or disconnected) or `legacyPeers == true`
    (any legacy peer in the room), clients stay on the **15 s** beat / **45 s** freshness
    cadence and send an immediate beat when `legacyPeers` flips `false → true`.

## 2. Why `PushDevice` and `TrustRoom` remain independent DO namespaces

Consolidating `PushDevice` or `TrustRoom` into `RegistryRoom` was explicitly rejected:

1. **`PushDevice` (`apns/{environment}/{token}`)**
   - **Cross-account global APNs token ownership**: one physical iPhone APNs token can
     move between accounts, organizations, and app reinstallations. Keeping a single
     per-token DO enforces authoritative `(scope, lease, epoch)` checks and permanent
     `retired:${installationId}` security watermarks (`apps/edge/src/notifications/push-device.ts`),
     guaranteeing that a stale `RegistryRoom` from a prior account or installation can
     never deliver alerts after logout or account switching.
   - **Unauthenticated revocation boundary**: `POST /notifications/revoke`
     (`apps/edge/src/revoke-route.ts`) is handled *before* WorkOS bearer verification
     (`apps/edge/src/index.ts`), routing directly to `PUSH_DEVICES.idFromString(bindingId)`
     with `{ scope, lease, epoch }` so logout/revocation succeeds even with expired auth
     without ever exposing a user's `RegistryRoom`.
   - **Cost resolved in place**: W3-3 eliminates `delivery:*` storage amplification inside
     `PushDevice` directly (**−80.0%** KV writes and **−68.4%** KV reads on 10 fresh
     sends, removing the up-to-512-key `list` scan per send) without compromising token
     isolation.

2. **`TrustRoom` (`t1/{userId}`)**
   - **Multi-org identity vs org-scoped registry**: `TrustRoom` is scoped to the user
     across *all* organizations (`t1/{userId}`), whereas `RegistryRoom` is org-scoped
     (`reg1/{orgId}/{userId}`). Device trust chains, E2E account keys, recovery records,
     and pairing mailboxes span every org the user belongs to and cannot live inside one
     org's registry room.
   - **Authoritative subscriber index for orphan sweep**: `apps/edge/src/ops/orphan-sweep.ts`
     queries `TrustRoom` (`GET /internal/subscribers`) alongside WorkOS memberships
     (`workosOrgs ∪ trustOrgs`) to enumerate every `reg1/{org}/{userId}` a user ever
     subscribed to — including orgs the user has since left — before judging any
     `ChatRoom` or R2 object an orphan.
   - **Negligible cost footprint**: after Wave 1 `T1` and Wave 2 `T2` / `T1-tune`,
     `TrustRoom` performs roughly **~1 SQLite write/week** (device trust or key record
     changes) and is no longer a material request or write-amplification driver.

## 3. Compatibility matrix

### `ChatRoom` (`chat2`, `e2e1`, `stub`)

| Pairing | `hello` / `state` negotiation | Streaming & durable sync behavior | `e2e1` / `stub` behavior | Frame isolation guarantee |
|---|---|---|---|---|
| **New Edge × Old Client** | Old client omits `hello.caps`; Edge sends exact pre-Wave-3 `state` (no `ephemeral` / `peers` / `allEphemeral`). | Old client pushes durable `FRAME.push` every 2 s; W3-2 cuts Edge SQLite writes on fresh/migrated rooms from 3 → 1 per push automatically. | Unchanged `e2e1` `"row"` envelope checks and `stub` `bad_push` retirement. | Old client **never** receives `0x0c` (`stream`) or `0x0d` (`peers`); if it somehow sent `0x0c`, Edge answers `error(bad_stream)`. |
| **New Client × Old Edge** | New client sends `hello.caps: ["ephemeral"]`; Old Edge ignores unknown `caps` and omits `ephemeral`/`peers`/`allEphemeral` from `state`. | New client decodes `ephemeral = false, allEphemeral = false` and stays on durable `FRAME.push` every 2 s (exact pre-Wave-3 behavior). | Unchanged `e2e1` durable rows (`UUID` batch ids) and `stub` handling; client never sends `0x0c`. | New client never sends `FRAME.stream` (`0x0c`) unless `state.ephemeral === true`. |
| **Mixed Room (Old + New on New Edge)** | New client gets `ephemeral: true, peers >= 1, allEphemeral: false` (via `state` or `FRAME.peers`); old client gets unchanged legacy `state`. | New host detects `allEphemeral == false`, flushes any deferred deltas durably at once, and falls back to durable `FRAME.push` so the old viewer sees live updates via `FRAME.row`. W3-2 still cuts writes 3 → 1 per push. When the last old peer leaves, Edge sends `FRAME.peers { allEphemeral: true }` to Wave 3 sockets. | Identical in `e2e1`: host switches to durable `"row"` envelopes when `allEphemeral == false`; `stub` rejects both `push` and `stream`. | Edge filters both `FRAME.stream` and `FRAME.peers` strictly to `socketState.ephemeral === true`; old sockets receive **0** `0x0c`/`0x0d` frames. |
| **All Wave 3 (New Edge + New Clients)** | All sockets get `ephemeral: true, allEphemeral: true` and live `peers` counts. | `peers == 0`: streaming commits defer locally (0 wire frames) with 30 s safety flush + boundary flush. `peers > 0`: host relays intermediate deltas via `FRAME.stream` (0 SQLite writes) + durable 30 s safety & boundary pushes; mid-run join triggers immediate catch-up. | `e2e1` seals `FRAME.stream` as `"row"` envelope with fixed AAD `batch_id = "stream"` and sender `device`; iOS `openStream` skips `unreadableRows` and `SessionStore` excludes `ephemeralSpans` from `RoomHeal`. `stub` refuses `stream` (`bad_stream`). | All sockets decode `0x0c`/`0x0d` via shared `protocol/vectors/chat-frames-v1.json`. |

### `RegistryRoom` (`conn_presence`, `notify`, `activity`)

| Pairing | `hello` / `state` negotiation | Presence & viewport `activity` behavior | `notify` (`N2`) behavior | Frame isolation guarantee |
|---|---|---|---|---|
| **New Edge × Old Client** | Old client omits `"conn_presence"`; Edge omits `connPresence`/`legacyPeers` from `state` and records `connPresence = false` on the socket attachment. | Old client keeps 15 s presence beats + 45 s TTL. Any piggybacked or HTTP `activity` still runs through W3-1 (stored on WS attachment / in-memory map, **0 `notify_kv` writes**). | Old clients with `"notify"` (Wave 2) continue using WS `notify`/`notified`; pre-Wave-2 clients keep HTTP `/notifications/*`. | Old client **never** receives `presence_gone` or `presence_mode` (shipped clients redial on unknown `t`). |
| **New Client × Old Edge** | New client sends `caps: ["trust","e2e1","notify","conn_presence"]`; Old Edge ignores `"conn_presence"` and omits `connPresence`/`legacyPeers`. | New client defaults `connPresence = false, legacyPeers = true` and stays on 15 s presence beats / 45 s freshness TTL; viewport `activity` rides the 15 s beat as before. | Negotiates `state.notify` independently if Edge is Wave 2+, otherwise falls back to HTTP. | New client sends no new client frame types for `conn_presence` (only `hello.caps`). |
| **Mixed Room (Old + New on New Edge)** | New client gets `connPresence: true, legacyPeers: true` (in `state` or via `presence_mode`); old client gets unchanged legacy `state`. | New client immediately sends a beat on `legacyPeers: false → true` and runs on 15 s beats / 45 s TTL so the old peer never marks it offline. W3-1 keeps `activity` at 0 SQLite writes for both. When the last old peer disconnects, Edge sends `presence_gone` + `presence_mode { legacyPeers: false }` to Wave 3 sockets only. | Independent per-socket `"notify"` cap; `activity` via WS presence, WS `notify`, or HTTP all converge in W3-1 with 0 SQLite writes. | Edge sends `presence_gone` and `presence_mode` **only** to `socketState.connPresence === true`; old sockets receive **0** unknown frames. |
| **All Wave 3 (New Edge + New Clients)** | All sockets get `connPresence: true, legacyPeers: false`; `presenceSnapshot` reconstructs live peers from WS attachments across DO hibernation. | Idle/background/headless beats relax to **120 s** with **180 s** safety TTL; disconnect emits immediate `presence_gone` (with UI `last_seen_at` clamp past 70 s). Active foreground chats keep renewing `activity` on the **15 s** tick (`< 45 s` lease, **0 SQLite writes**). | WS `notify`/`notified` (20:1) active; W3-1 removes SQLite writes for `activity` notifications on both WS and HTTP paths. | All sockets handle `presence_gone` and `presence_mode` without redialing. |

## 4. Local `wrangler dev` before/after measurements

> **Important scope caveat:** Every figure below is a **local `wrangler dev` measurement**,
> **not** production Cloudflare billing. Measurements compared isolated local workerd
> instances running **before** (`origin/main` @ `5480bcdc`, port `27755`) vs **after**
> (Wave 3 `9fad7814`, port `27756`), each with `--local --var AUTH_MODE:dev` and separate
> `--persist-to` directories. A measurement-only local wrapper (not committed) re-exported
> all Edge DO classes verbatim and stubbed `APNsSender` to return `{ result: "sent" }`
> (**0 live Cloudflare API or APNs network calls**). Multi-minute cadences in (a2) and (b)
> were driven deterministically without wall-clock sleeps. SQL spans and billed request
> equivalents (`DO HTTP + WS/20 + alarms`) were captured via
> `node scripts/ops/edge-billing-local.mjs --since <MARK> --port <PORT> --json`.

| Scenario | Before (`5480bcdc`) | After (`9fad7814`) | Delta | Verification & breakdown |
|---|---|---|---|---|
| **(a1) 20 foreground `presence` + `activity` refreshes** (`RegistryRoom`, 2 clients) | `20` WS → `1.00` billed; **`42` rowsW**, `57` rowsR | `20` WS → `1.00` billed; **`0` rowsW**, `0` rowsR | **−100% rowsW** (`42 → 0`), **−100% rowsR** | Before: `INSERT:notify_kv` 40 calls / 42 written (2 one-time PK autoindex inserts on frame 1 + 2 writes/frame). After (W3-1): stored on WS attachment, 0 SQLite ops. |
| **(a2) 10-min simulated idle presence cadence** (`RegistryRoom`, 2 clients, deterministic) | `80` WS (`40`/client @ 15 s) → **`4.00` billed** (`2.00`/client); `0` rowsW | `10` WS (`5`/client @ 120 s) → **`0.50` billed** (`0.25`/client); `0` rowsW | **−87.5% WS & billed** (`80 → 10`) | After verified `connPresence: true, legacyPeers: false` on both `desktop` and `ios`; all beats relayed to peer. |
| **(a3) 10 steady-state `RegistryRoom` row pushes** (after 1 warmup push) | `10` WS → `0.50` billed; **`30` rowsW**, `190` rowsR | `10` WS → `0.50` billed; **`20` rowsW**, `170` rowsR | **−33.3% rowsW** (`30 → 20`), **−10.5% rowsR** | Before: `INSERT:rows` = 20, `INSERT:meta` (`meta:seq`) = 10. After (W3-2): `INSERT:rows` = 20, `INSERT:meta` = **0**. |
| **(b1) 60 s simulated streaming turn, 0 viewers** (`ChatRoom`, 30 commits @ 2 s, after 1 pre-turn push) | `30` `push` (`30` WS → **`1.50` billed**); **`90` rowsW**, `90` rowsR | `2` deferred `push` (`2` WS → **`0.10` billed**); **`2` rowsW**, `2` rowsR | **−93.3% WS/billed**, **−97.8% rowsW** (`90 → 2`) | Before: `INSERT:rows` = 60 (table + `UNIQUE`), `INSERT:meta` (`meta:headSeq`) = 30. After (W3-2 + W3-4): 2 durable pushes (30 s safety + turn end), 1 write each. |
| **(b2) 60 s simulated streaming turn, 1 `ephemeral` viewer** (`peers == 1, allEphemeral == true`) | `30` `push` (`30` WS → `1.50` billed); **`90` rowsW**, `90` rowsR | `28` `stream` + `2` `push` (`30` WS → `1.50` billed); **`2` rowsW**, `2` rowsR | **−97.8% rowsW** (`90 → 2`), **−97.8% rowsR** | Viewer verified receiving all **28 `FRAME.stream` (`0x0c`, `device: "dev-host"`) + 2 `FRAME.row`**; host received **2 `FRAME.ack`** (0 for streams). |
| **(b3) 60 s simulated streaming turn, 1 legacy viewer** (`peers == 1, allEphemeral == false`) | `30` `push` (`30` WS → `1.50` billed); **`90` rowsW**, `90` rowsR | `30` `push` (`30` WS → `1.50` billed); **`30` rowsW**, `30` rowsR | **−66.7% rowsW** (`90 → 30`), **−66.7% rowsR** | Pure W3-2 storage cut (`INSERT:rows` 60 → 30, `INSERT:meta` 30 → 0). Legacy viewer verified receiving **30 `FRAME.row`** and **0 `0x0c` / 0 `0x0d`**. |
| **(b4) `POST /checkpoint` prune of 31 rows** (`ChatRoom`, after `(b3)`) | `1` DO HTTP → `1.00` billed; **`43` rowsW**, `64` rowsR | `1` DO HTTP → `1.00` billed; **`43` rowsW**, `70` rowsR | **0% rowsW** (`43 → 43`) in local `workerd`; `+6` rowsR (1st empty check) | Both measured `DELETE:rows` = 31, `INSERT:blobs` = 4, `INSERT:meta` = 8 (`sqlite_master` confirmed `sqlite_autoindex_rows_1` present on before, absent on after; local `workerd` counts `UNIQUE` index writes on `INSERT` but not `DELETE`). After adds 7 one-time `SELECT:sqlite_master` reads on the first empty checkpoint (`−1` `SELECT:meta`). |
| **(c) 10 `PushDevice /send` calls** (5 advancing + 5 unchanged/stale `badgeRevision`, local stub `APNsSender`) | `10` DO HTTP → `10.00` billed; KV spans: `25` `put`, `40` `get`, `10` `list` (`55` entries); **`25` KV rowsW**, **`95` KV rowsR** | `10` DO HTTP → `10.00` billed; KV spans: `5` `put`, `30` `get`, `0` `list`; **`5` KV rowsW**, **`30` KV rowsR** | **−80.0% KV rowsW** (`25 → 5`), **−68.4% KV rowsR** (`95 → 30`) | `edge-billing-local.mjs` reports `0` SQL rows for both because `PushDevice` uses DO KV API (`_cf_KV` → `durable_object_storage_{get,put,list}` spans). Post-run `_cf_KV` table held **12 rows (10 `delivery:*`) before vs 2 rows (0 `delivery:*`) after**. At steady-state 512 deliveries, eliminating `list` removes up to 512 reads/send. |
| **(d) Mixed old + new compatibility** (`ChatRoom` + `RegistryRoom` on Wave 3 Edge; plus New Client × Old Edge) | Old Edge omits `ephemeral`/`peers`/`allEphemeral` and `connPresence`/`legacyPeers` on Wave 3 `hello` | Wave 3 clients see `allEphemeral: false` / `legacyPeers: true` while legacy is joined, fall back cleanly, and receive `peers: 0, allEphemeral: true` / `presence_gone` + `presence_mode(false)` on legacy disconnect | **Pass** (0 protocol violations) | Past `probe`/`probeOk` barriers, legacy sockets received **0 `0x0c`**, **0 `0x0d`**, **0 `presence_gone`**, and **0 `presence_mode`** frames. |

## 5. Phased rollout & retirement plan

### Phase 0 — Edge deploy (`apps/edge`)

- Deploy `apps/edge` first via the standard `main` deploy workflow.
- **Immediate savings (no client update required):** `W3-1` (0 SQLite writes on viewport
  `activity`), `W3-2` (0 `meta:seq` / `meta:headSeq` writes, no `UNIQUE(batch_id)` on new
  `ChatRoom`s and lazy drop on checkpoint), and `W3-3` (in-memory `PushDevice` delivery
  dedupe).
- **Zero-risk gating:** `W3-4` (`ephemeral`) and `W3-5` (`conn_presence`) stay strictly
  dormant for pre-Wave-3 clients until they advertise those capabilities in `hello.caps`.

### Phase 1 — Client rollout & CI ops guard

- **Desktop & headless engines (auto-update):** ship Step 2 (`ephemeral` streaming +
  `conn_presence` + 15 s foreground activity / 120 s idle beat split).
- **iOS (TestFlight):** Step 3 is committed on `cypher/do-cost-wave3` (`95a7ea02`,
  193/193 simulator Sync XCTests passing); ship the matching iOS build with
  `ChatFrameType.stream`/`peers`, `ephemeralStreamBatchId = "stream"`,
  `ephemeralSpans` `RoomHeal` exclusion, and `conn_presence` 180 s TTL / 45 s legacy
  fallback.
- **CI `CLOUDFLARE_OBSERVE_API_TOKEN` & `cf-usage.py` guard:** configure the read-only
  `CLOUDFLARE_OBSERVE_API_TOKEN` secret (Account Analytics Read + Billing Read) in GitHub
  Actions and verify `.github/workflows/cf-usage-guard.yml` (`python3 scripts/ops/cf-usage.py
  --fail-at 80 --daily-check`) succeeds with `cycle_from_subscription: true` and separate
  `monthly_budget` / `daily_check` verdicts.

### Phase 2 — Observability exit criteria (before removing fallbacks)

Do not start Phase 3 cleanup until **all three** criteria hold:

1. **`RegistryRoom` `device_seen` capability coverage:** inspect `device_seen` caps across
   active devices (`at` within the last 30–90 days) and confirm active desktop, headless,
   and iOS devices advertise `["trust", "e2e1", "notify", "conn_presence"]` (no active
   multi-device rooms pinned to `legacyPeers: true` or `allEphemeral: false`).
2. **Cloudflare DO analytics verification:** across at least 14 consecutive post-rollout
   days in `durableObjectsPeriodicGroups` (`rowsWritten`, `rowsRead`) and
   `durableObjectsInvocationsAdaptiveGroups` (`http`, `alarm`, `hibernation` per
   namespace), confirm:
   - sustained `RegistryRoom` + `ChatRoom` `rowsWritten` reduction relative to the
     2026-12-24..12-31 baseline;
   - sustained `RegistryRoom` `hibernation` beat reduction matching `conn_presence`;
   - zero regression in notification delivery reliability, presence accuracy, or chat
     reconnect/heal errors.
3. **TestFlight 90-day build expiry floor:** TestFlight builds expire 90 days after
   upload (for example, pre-Wave-3 iOS build b65 uploaded on 2026-12-31 expires around
   **2027-03-31**). Wait past the expiry date of the last pre-Wave-3 TestFlight build and
   confirm desktop/headless auto-update stragglers have cleared via `device_seen`.

### Phase 3 — Retirement & cleanup checklist

Execute only after Phase 2 exit criteria pass (and with explicit owner sign-off for
destructive migrations):

- [ ] **Remove legacy 15 s `presence` / `legacyPeers` fallback:** delete `legacyPeers` /
  `presence_mode` negotiation branches in `apps/edge/src/registry/registry-room.ts`,
  `crates/sync/src/registry/{frames,actor}.rs`, `crates/engine/src/host/workspace_host/presence.rs`,
  and iOS `RegistryClient.swift` / `WorkspaceStore.swift`, keeping `conn_presence`
  (120 s safety beat / 180 s TTL + `presence_gone`) alongside the 15 s foreground
  `activity` lease refresh.
- [ ] **Remove legacy `ChatRoom` `UNIQUE(batch_id)` lazy migration path:** remove
  `hasLegacyRowsIndex`, `ChatLogCache.rowsIndexClean`, and the `DROP TABLE rows` branch
  in `apps/edge/src/chat/chat-log.ts` once every active `ChatRoom` has checkpointed or
  been verified index-free.
- [ ] **Remove non-`ephemeral` push fallback & legacy `notify_kv` reads:** remove the
  `allEphemeral == false` per-2 s durable streaming fallback in `ChatClient`/`DocHost`
  and iOS, and remove the read-only `this.get("target:${chatId}")` legacy fallback in
  `apps/edge/src/notifications/notifications.ts` (`currentTarget`), optionally purging
  stale `notify_kv` `activity` / `target:*` keys during the daily alarm.
- [ ] **Retire `SessionRoom` (`SESSION_ROOMS`):**
  1. Confirm **zero** requests and **zero** alarms on the `SessionRoom` namespace in
     Cloudflare analytics for ≥30 consecutive days (`apps/edge/src/legacy/session-room.ts`
     is already a 410 stub with an empty no-op `alarm()`).
  2. Confirm no pending recovery or orphan-sweep dependency references `SESSION_ROOMS`.
  3. Obtain **explicit owner sign-off**, then add a Wrangler migration in
     `apps/edge/wrangler.jsonc` with `"deleted_classes": ["SessionRoom"]` (following the
     existing `v6-remove-sync-v3` pattern), remove the `SESSION_ROOMS` binding, remove the
     `SessionRoom` export from `apps/edge/src/index.ts`, and delete
     `apps/edge/src/legacy/session-room.ts`.
