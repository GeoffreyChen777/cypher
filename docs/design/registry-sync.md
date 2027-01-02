# Registry sync — the workspace index without a CRDT

The registry is the workspace index behind the sidebar: devices, spaces, chats and session
status. It syncs as a table of rows with per-field last-writer-wins clocks through the
RegistryRoom Durable Object (`reg1/{org}/{user}`), not as a CRDT document.

## Why

The sidebar's data is a keyed set of rows with independently updatable scalar fields — a
replicated table, not a document. Every write already flows through one Durable Object, so
that object can be the authority and keep **current state only**:

- 10,000 sessions ≈ a few MB of rows, bounded forever; history is discarded the moment it
  stops being true.
- The Durable Object cold-starts by reading a SQLite table: no history replay, no wasm, no
  compaction. A CRDT doc here kept growing history that the Durable Object had to replay or
  re-export in wasm under a CPU limit, and that is how such a room wedges.
- Same-field conflicts resolve by last-writer-wins, as a Loro map would, in a few dozen
  lines of auditable code (per-field hybrid logical clocks).

Session docs (transcripts) stay on Loro, because concurrent text has no "newest wins"
answer ([chat2 sync](chat2-sync.md)).

## Topology

```
engine A ── RegistryDoc (rows + pending ops, SQLite-persisted) ── RegistryClient ─┐
                                                                                  ├─ RegistryRoom DO (reg1/{org}/{user})
engine B ── RegistryDoc ── RegistryClient ────────────────────────────────────────┘   rows table + seq counter
```

- **RegistryRoom DO** (`apps/edge/src/registry/registry-room.ts`): authoritative row table in DO SQLite.
  Applies pushed ops with per-field LWW (HLC compare), bumps a monotonic `seq` per batch,
  broadcasts merged rows to every socket. Cursor sync: a client joining with `cursor=N`
  gets only rows with `seq > N`. Pure merge logic lives in `registry-core.ts` (unit-tested;
  mirrored 1:1 in Rust).
- **RegistryDoc** (`crates/doc/src/registry.rs`): the client-side table. Authoritative rows
  (server truth) + a pending-op queue (offline writes, replayed as an overlay for reads).
  Serialized whole into `DocsStore` (`registry1` snapshot row) — offline restarts keep
  full state, cursor, and queue.
- **RegistryClient** (`crates/sync/src/registry.rs`): WS transport — hello/cursor handshake,
  push/ack, rows broadcasts, presence, probe/redial liveness, reconnect with backoff. Fills
  the `RoomStatsSnapshot` that the SyncStatus RPC and `cypher sync` render.

## Wire protocol (JSON text frames)

Client→server:

| frame | shape |
|---|---|
| hello | `{t:"hello", cursor: number\|null, device, caps?: ["trust", "e2e1", "notify", "conn_presence", "paged_sync"]}` — must be first; `caps` names the optional server frames the client understands |
| push | `{t:"push", batch, ops: [Op]}` |
| presence | `{t:"presence", at}` |
| probe | `{t:"probe"}` |

Server→client:

| frame | shape |
|---|---|
| state | `{t:"state", seq, full, rows, gcFloor, presence, trust?: {length}}` — hello reply; `full=false` ⇒ rows are the `seq > cursor` delta; `trust` (the user's trust chain length) only for a `trust`-capable hello when the room knows it |
| state_paged | `{t:"state_paged", seq, full, gcFloor}` — sent instead of `state` only to sockets whose hello declared `caps: ["paged_sync"]` when the SQLite size estimate of pending `rows` exceeds `512 KiB`. Leaves the socket unready (`ready = false`, no row broadcasts) so the client fetches pages over HTTPS (`GET /rows?paged=1`) and re-sends `hello(cursor: baseSeq)` on the **same WebSocket** for a fast incremental join |
| rows | `{t:"rows", seq, rows}` — merged full rows for every touched row, broadcast to all sockets |
| ack | `{t:"ack", batch, seq, applied}` |
| presence | `{t:"presence", device, at}` |
| probe-ok | `{t:"probe-ok", seq}` |
| trust | `{t:"trust", length}` — the user's trust chain grew; only to sockets whose hello declared `caps: ["trust"]`, because clients redial on a frame type they do not know. A hint: devices still read and verify the chain (docs/design/do-cost.md, T1) |

`Op = {kind, id, op: "upsert"|"update"|"delete", set?: {field: value|null}, hlc, clocks?}`
`Row = {kind, id, seq, deleted, delHlc?, fields, clocks}`

**Size.** An op is at most 16 Ki (`JSON.stringify(op).length`, UTF-16 units): a row is an
index entry, never a document. The server refuses the whole batch of an op over the cap
(`invalid_op`), and its error names no batch, so the client can't retire one. Writers
therefore stay under it: bot records are refused over 14 Ki (`RECORD_MAX_BYTES`), and a
session row fits its `subagents` projection to the room the row has (settled runs keep a
short task and their last progress line, then running ones, then the runs settled longest
ago go). A pending batch that still holds an op over the cap is never pushed: it stays
while this device's overlay reads something from it, and is dropped once the stored rows
override every op of it.

## Merge rules (identical in TS, Rust and Swift; shared test vectors)

The vectors are in `protocol/vectors/registry-core-v1.json`; see
[protocol/README.md](../../protocol/README.md).

- HLC strings `"{ms:013}-{counter:06}-{device}"` — lexicographic order = causal order,
  device id breaks ties totally.
- A field set applies iff its clock > the stored clock for that field. `null` deletes the
  field (still a clocked write).
- `update` ops never create or revive rows; `upsert` creates, and revives a tombstone iff
  newer than `delHlc`.
- Except for kinds whose tombstone is final (`finalTombstones` in
  `protocol/vectors/registry-core-v1.json`: `chats`, `sessions`): their delete wins whatever
  the row's clocks, and no op revives them. A chat id is never reused, so every write after
  its delete comes from a writer that hadn't heard of it (docs/design/cloud-delete.md,
  "Tombstone-then-revive").
- `delete` tombstones iff newer than `delHlc`; fields and clocks are cleared. Tombstones GC after 30 days (daily alarm); `gcFloor` forces a full resync for
  cursors older than the horizon.
- Re-applying any op is a no-op (`>` compare) — reconnect re-pushes are idempotent by
  construction.

## Cursor + recovery

- `seq` bumps once per accepted batch; every touched row is stamped with it. Delta sync is
  `SELECT * WHERE seq > cursor`.
- Server behind the client (`state.seq < cursor`, e.g. wiped DO storage): the client keeps
  its rows and re-seeds the server from them with **original per-field clocks** (`clocks`
  on the op), so nothing is lost.
- Local-only rows on a full resync re-seed the same way; unpushed writes always live in
  the pending queue and replay over whatever the server returns.

## Paginated HTTPS pull (`GET /rows?paged=1`) and `state_paged` handoff

Large registries (10+ MiB across thousands of rows) exceed mobile WebSocket frame limits
and make single-frame joins slow or fragile.

- **Query parameters** (when `paged=1` is passed to `GET /registry/:orgId/rows`; omitting
  `paged=1` preserves the legacy unpaged JSON response unchanged):
  - `maxBytes`: soft serialized byte budget per page (default `1_048_576`, clamped to `64 KiB..4 MiB`).
  - `maxRows`: row cap per page (default `1000`, clamped to `1..5000`).
  - `afterKind` / `afterId`: `(kind, id)` keyset continuation cursor for `full=true` scans.
  - `since`: delta cursor (same `full` decision as WS `hello`: `cursor === null || cursor < gcFloor || cursor > seq`).
- **Full pagination (`full: true`)**:
  - Ordered by primary key `(kind, id)` (`WHERE (kind > ? OR (kind = ? AND id > ?)) ORDER BY kind, id LIMIT maxRows + 1`).
  - Always returns at least 1 row when any remain so an oversized single row never deadlocks.
  - Response: `{ seq, full: true, gcFloor, rows, presence, hasMore, nextAfterKind?, nextAfterId? }`.
  - Clients record `baseSeq = page1.seq`, pull continuation pages with `since` omitted, restart from page 1 (bounded retries) if `lastPage.gcFloor > baseSeq` or `lastPage.seq < baseSeq`, and apply the accumulated snapshot atomically at `seq = baseSeq, full = true`. The follow-up `hello(cursor: baseSeq)` on the same WebSocket reconciles all concurrent writes/deletes that landed during the scan.
- **Delta pagination (`full: false`)**:
  - Ordered by `(seq, kind, id)` (`WHERE seq > cursor`), never splitting rows sharing the same `seq` batch across pages (always emits at least one complete `seq` batch).
  - Intermediate pages return `{ seq: lastEmittedSeq, full: false, gcFloor, rows, presence, hasMore: true, nextSince: lastEmittedSeq }`; the final page returns `{ seq: roomSeq, full: false, gcFloor, rows, presence, hasMore: false }`.
- **Mixed-version compatibility matrix**:

| Edge \ Client | Old client (no `paged_sync`, unpaged `GET /rows`) | New client (`caps: ["paged_sync"]`, `paged=1`, 32 MiB fallback ceilings) |
| --- | --- | --- |
| **Old Edge** (ignores `paged_sync` & `paged=1`, omits `hasMore`) | Legacy single-frame `state` / unpaged `/rows` (unchanged). | `hello` receives single `state` (accepted up to 32 MiB on iOS/Rust); `/rows` omits `hasMore` → treated as single-page response (accepted up to 32 MiB). |
| **New Edge** (`state_paged` > 512 KiB, `GET /rows?paged=1`) | Never sent `state_paged` (capability-gated); unpaged `/rows` unchanged. | Large `hello` gets `state_paged` (`ready = false`) → client pulls `GET /rows?paged=1` → re-sends `hello(cursor: baseSeq)` on same WS for tiny delta `state` join. |

## Presence and operations

- Presence is ephemeral: an in-memory map in the Durable Object, 15 s client beats and a
  45 s freshness window in the host, which falls back to probing a peer over the device
  relay. A peer whose beats resume clears its dial cooldown in the link cache, once per
  return: a peer that is alive but can't be reached keeps its backoff.
- `/registry/:orgId/stats` carries per-device push attribution (`pushOutcomes`), the
  surface for debugging a device whose writes are not landing.
- The daily alarm takes a nightly R2 backup of the row table (seq-monotonic guard) and GCs
  tombstones. `/registry/:orgId/rows` is a repair read, and `POST /registry/:orgId/reset`
  is an operator wipe; the devices re-seed it automatically.
- A `chats` row that stays a tombstone for 24 h has its cloud data (ChatRoom, R2 objects,
  notification state) wiped by the same alarm: [Deleting a chat's cloud data](cloud-delete.md).
