# Deleting a chat's cloud data

Status: built on `cypher/cloud-delete` (2026-11-28), Worker-only, not deployed. Covers every
shipped client once the Worker deploys: nothing in the engine or the iOS app changes.

Deleting a chat used to remove only its registry row and its local data. Its ChatRoom
Durable Object (log rows, checkpoint, frontier, sidecars), its nightly R2 backup and its
notification state stayed on Cloudflare forever. Now the owner's RegistryRoom wipes them
once the row has stayed deleted for a grace period (24 h by default).

## 1. Every per-chat object on the Edge

"Deleted after this change" is what happens once a `chats` row is tombstoned and stays so
for the grace period ([§3](#3-the-wipe)).

| Object | Where | Key shape | Written by | Deleted after this change |
| --- | --- | --- | --- | --- |
| Log rows (`rows`: seq, device, batch id, bytes) | ChatRoom DO SQLite | DO `idFromName("chat2/{chatId}")` | `POST /chat2/:id/rows`, WS `push` (`chat/chat-log.ts` `appendRow`) | `deleteAll()` in `ChatRoom.internalWipe` |
| `meta` (owner, headSeq, seqFloor, checkpointSeq, backup marks, push attribution, sidecar content types) | ChatRoom DO SQLite | same DO | every claiming request; the alarm | same `deleteAll()` |
| Blobs: `checkpoint`, `checkpoint-frontier`, `sidecar-tail`, `sidecar-diff` | ChatRoom DO SQLite `blobs` (chunked, `blobs.ts`) | same DO | `POST /checkpoint`, `PUT /tail`, `PUT /diff` | same `deleteAll()` |
| Backup alarm | ChatRoom DO | same DO | `markBackupDirty` (one day after the first write of a day) | `deleteAlarm()` before `deleteAll()` |
| Nightly backup | R2 `cypher-blobs` | `backup/chat2/{chatRoomDoId}/latest.json` (**DO id**, hex) | `ChatRoom.alarm` | `deleteChatR2` (exact key) |
| Tool-output sidecars, the "previews" `blob-route.ts` serves (read-only since `d94eef57`) | R2 `cypher-blobs` | `blob/{userId}/{chatId}/{partId}` and `….diff` (**user id + chat id**) | nothing today; older hosts uploaded them | `deleteChatR2` (list + delete the prefix) |
| Retired s2 backup | R2 `cypher-blobs` | `backup/{chatId}/latest.loro` (**chat id**) | the retired SessionRoom (removed in `dffb88ce`) | `deleteChatR2` (exact key), only when the ChatRoom confirmed this user as owner |
| Notification state | owner's RegistryRoom SQLite `notify_kv` | `enqueued:`, `enqueuedAt:`, `eventState:`, `eventStatus:`, `resumedAt:`, `run:`, `target:` + `{chatId}` | `notifications.ts` (host events, activity, claims) | `Notifications.forgetChat` |
| Unread marker | RegistryRoom `notify_unread` | `chat_id` | delivered notices | already pruned when the chat row is deleted (`pruneUnread`); `forgetChat` too |
| Outbox events | RegistryRoom `notify_events` | notice id, `chatId` inside | queued notices | already dropped on flush when the row is deleted; `forgetChat` too |
| Registry rows `chats/{id}`, `sessions/{id}` | RegistryRoom `rows` | `(kind, id)` | clients | tombstoned by the client; tombstone purged by the 30-day GC (unchanged) |
| Registry backup | R2 `backup/registry/{registryDoId}/latest.json` | per user, not per chat | `RegistryRoom.alarm` | unchanged: the next backup holds the tombstone with no fields |
| Retired s2 session room | SessionRoom DO `s2/{chatId}` (410 stub) | chat id | nothing since `dffb88ce` | **not wiped**: the whole namespace goes with the planned `deleted_classes` migration (`apps/edge/src/legacy/session-room.ts`) |
| Pending nudge | DeviceRoom `pending_nudges` (host's room) | `chat_id` | `POST /device/:id/nudge` while the host is offline | not wiped: capped at 256 per device, drained on the host's next join |
| Attachments | none | `PUT /attachments/*` was always acknowledged and discarded | — | nothing stored |
| Plan bodies | none on the Edge | plan text lives in the workspace chat's own doc and `botWork` rows (`docs/design/plan-body.md`) | — | with that chat / the rows |

Nothing else on the Edge is keyed by chat id: BotRoom, TrustRoom and PushDevice state is
per bot, user or phone.

## 2. What deletes do today, and how a deleted row comes back

### Corrections to the starting brief

- Confirmed: `DeleteChat` (`crates/engine/src/rpc/mutate.rs`) tombstones the `chats` and
  `sessions` rows and purges local data only; the ChatRoom's only wipe was the owner-auth
  `POST /chat2/:id/reset`, which no client calls; `backup/chat2/{doId}/latest.json` is
  never deleted.
- Imprecise: tombstones are GC'd after 30 days **only when the room's alarm runs the
  backup pass** (`RegistryRoom.alarm` returns early unless `backupDirty`). A room with no
  further pushes keeps its tombstones indefinitely.
- Wrong in the code comment: `DeleteChat` says child rows "are tombstoned in the same
  mutation". They are not: the parent row goes synchronously, each child row in its own
  batch inside the spawned teardown task, after its run is interrupted. A crash in
  between leaves live child rows under a deleted parent.

### Which rows each delete tombstones

| Delete | Rows tombstoned | What it leaves live |
| --- | --- | --- |
| Desktop `DeleteChat` | the chat + `sessions` row; then, async, each **direct** child (`child.parentChatId`) | grandchildren; children if the engine stops mid-task |
| iOS `deleteChat` (`WorkspaceStore.swift`) | asks the host's `Mutate deleteChat` when online, then tombstones the chat and its **direct** children in one batch | grandchildren |
| `DeleteSpace` (`RegistryDoc::delete_space`) | the space and every chat/session row whose `spaceId` matches, in one batch. Child chats copy the parent's `spaceId` (`entities.rs` child create), so subagents at any depth go too | quick chats are never in a space; nothing else |
| `delete_bot` | the bot, its chat and every hidden thread, and its records, in one batch | the threads' own subagent chats |
| Host orphan sweep (`host/spaces.rs`) | the host's own chats whose space is gone | other devices' chats |

The desktop's `DeleteChat` runs on the local engine without `targetDeviceId`: for a chat
hosted on another device, that host is not told. Its run, if any, keeps going.

The Edge now closes the gaps in this table itself ([§3.3](#33-children-of-a-deleted-chat)).

### Tombstone-then-revive

`applyOp` revives a tombstone with any `upsert` whose clock is newer than `delHlc`
(`update` never revives). Searched every `upsert` of a `chats` row:

| Flow | Revives a deleted row? | Gap |
| --- | --- | --- |
| Claim-on-first-command (`WorkspaceHost::claim_chat`, used by run commands, `note_message` per persisted message, `touch_chat_activity`) | **yes**: a deleted row reads as missing, so the next claim upserts it again | while a run on a host that wasn't told keeps writing (minutes to hours), or a queued command drains later |
| Local→synced profile import re-run (`host/local_import.rs`) | yes, if an imported chat was deleted before a partial import is resumed (it skips only live rows) | until the next boot that resumes the import |
| A device offline with unpushed writes made after the delete | yes, when they are upserts (claims) | as long as it stays offline; rare because runs need the network |
| Moves (`rehome_chat`), archive/unarchive, rename, config | no: `update` ops | — |
| Forks, side-chat promotion, new chats, subagents | no: new ids (a promoted side chat never had a row) | — |
| Re-seed after a registry reset (`rowToSeedOp`) | no: a tombstone re-seeds as a delete with its original clock | — |

**Grace: 24 hours** (`CHAT_WIPE_GRACE_MS`). It covers straggling runs and short offline
stretches. A revive after the wipe is recoverable: the room comes back empty, and a
device that still has the chat's doc re-seeds it (`headSeq` behind its cursor,
`crates/sync/src/chat_client.rs`). The deleting device has already purged its copy, so a
revive that only that device could cause has nothing left to lose.

## 3. The wipe

```mermaid
flowchart LR
  P["push: chats row → tombstone"] --> Q["chat_wipes: pending, due = now + grace"]
  R["push: upsert newer than delHlc"] --> X["entry deleted (cancelled)"]
  Q --> A["RegistryRoom alarm at due"]
  A --> C{"row live?"}
  C -- yes --> X
  C -- no --> K["tombstone live children"] --> W["wipe ChatRoom (re-check inside blockConcurrencyWhile)"]
  W -- "foreign owner" --> S["skipped"]
  W -- error --> B["attempts+1, backoff"] --> A
  W -- ok --> D["delete R2 keys, forget notification state"] --> OK["wiped"]
```

### 3.1 Where it runs and when

In the owner's RegistryRoom (`apps/edge/src/registry/chat-wipes.ts`), from its existing
alarm. The room sees every tombstone as it lands, knows the user, and already wakes once a
day after any push for the backup. No new Durable Object class, Worker cron, queue or
client change.

- Every applied batch (client push or Edge-minted) passes its row changes to
  `ChatWipes.observe`. A `chats` row becoming a tombstone inserts a `pending` entry
  (`INSERT OR IGNORE`) due at `now + grace`, server time. A `chats` row becoming live
  (revived, or created over a purged tombstone) deletes the entry.
- `scheduleAlarm` takes the earliest pending `due` next to the notification and backup
  deadlines. A deletion therefore costs at most one extra alarm, at its due time, unless
  it coincides with the backup; idle rooms are never woken otherwise.
- `alarm()` runs up to 4 due entries per invocation (`WIPES_PER_ALARM`: three
  subrequests each, inside the 50-subrequest budget next to the notification flush's
  32). More due entries re-arm the alarm one second later.
- Backfill: the first authed request a room serves after the deploy queues every `chats`
  tombstone already in the table (meta `chatWipeBackfill`), so chats deleted up to 30 days
  before the deploy are wiped too. Older deletions and idle users are the sweep's job
  ([§5](#5-for-the-orphan-sweep)).

### 3.2 One entry

Table `chat_wipes` in the RegistryRoom:

| Column | Meaning |
| --- | --- |
| `chat_id` (PK) | registry row id |
| `user_id` | the room's user (from the push's verified user header) |
| `state` | `pending`, `wiped`, `skipped` (foreign room or a non-room id), `failed` |
| `del_hlc`, `queued_at`, `due` | the tombstone clock, when queued, the next attempt |
| `attempts`, `last_error` | failures so far |
| `room_done`, `room_owner` | the ChatRoom step finished, and who owned the room |
| `done_at` | when it finished |

Steps when an entry comes due:

1. The row is re-read. Live: the entry is deleted and nothing happens.
2. Live child rows are tombstoned ([§3.3](#33-children-of-a-deleted-chat)).
3. Ids outside the room id pattern (`ID_RE`) never had a room: `skipped`.
4. ChatRoom: inside `ctx.blockConcurrencyWhile` the row is checked again and
   `wipeChatRoom` posts `/internal/wipe` to `CHAT_ROOMS.idFromName("chat2/{chatId}")`,
   with the user in `x-cypher-wipe-owner`. No push can revive the row between the check
   and the wipe. The ChatRoom refuses (409) when another user owns it: `skipped`, and no R2
   key is touched.
5. R2 (`deleteChatR2`): the backup by DO id, the tool-output prefix by user and chat id,
   and the retired s2 backup when the room's owner was this user.
6. `Notifications.forgetChat`, then `wiped`.

A failure in step 4 or 5 adds an attempt and retries after 15 min, 1 h, 6 h, then daily; the
8th failure leaves the entry `failed` (visible in `/registry/:org/stats` as `chatWipes`).
`room_done` keeps a retry from calling the ChatRoom again once its step succeeded. Every
step is idempotent: a second wipe of an empty room, or a delete of a missing R2 key,
changes nothing.

Never twice: finished entries stay for 90 days (`FINISHED_RETAIN_MS`), past the 30-day
tombstone GC. A tombstone pushed again onto a purged or reset row hits `INSERT OR IGNORE`
and leaves the finished entry alone. A revive deletes the entry, so a later delete of the
same chat queues a fresh wipe, which is right: the room may have been re-seeded.

Tombstone GC: entries live in their own table, so the GC that deletes tombstone rows
never drops one. A missing row counts as not live when the wipe runs. `/reset` keeps the
table for the same reason.

### 3.3 Children of a deleted chat

When a deleted chat's wipe comes due, the RegistryRoom tombstones every live `chats` row
whose `child.parentChatId` names it, with its `sessions` row, in one Edge-minted batch
through the normal apply path (seq, broadcast to sockets, notifications, backup). Its clock
is `max(now, newest clock on either row + 1 ms)` with device `edge`, so it beats every
client write. Those tombstones queue their own entries with a full grace period; their
children follow one level per grace. This covers grandchildren, bot threads' subagents and
a desktop cascade cut short. A host that writes to such a child again revives it and
cancels its wipe like any revive.

### 3.4 The ChatRoom side

`ChatRoom.internalWipe` (`apps/edge/src/chat/chat-room.ts`):

- reachable only Worker-internally: the `/chat2/*` route forwards a closed list of
  sub-paths (`room-routes.ts`, pinned in `src/index.test.ts`), and a request carrying the
  Worker's user header is refused (404);
- closes live sockets (4410), `deleteAlarm()`, `deleteAll()`, resets its memory mirrors and
  writes nothing afterwards; an empty room bills no storage;
- a later request on the same instance (a straggler dialing the deleted chat) gets its
  tables back as on a fresh instance. That client, not the wipe, re-creates the room; a
  room re-created that way is the sweep's to find.

### 3.5 Switches and cost

- `CHAT_WIPE_GRACE_MS` (Worker var, milliseconds, default 86 400 000).
- `CHAT_WIPE_DISABLED = "true"` keeps queueing entries but never runs them (kill switch);
  unset afterwards, the queued wipes run on the next alarm.
- Cost per deleted chat: one row written in `chat_wipes` (plus its update when it
  finishes), one ChatRoom request, one R2 list (class A) and one R2 delete, and at most one
  RegistryRoom alarm. Deletions are user actions, so this is noise next to the
  [DO cost](do-cost.md) baseline (about 36k billed requests a day). No room gains a
  recurring alarm.

## 4. Tests

- `apps/edge/src/registry/chat-wipes.test.ts` (Node): grace parsing, backoff, row
  transitions, the cascade clock beating skewed clocks, `deleteChatR2` key families,
  ownership gate for the s2 backup, prefix safety for chat ids like `chat2`, batching.
- `apps/edge/test/workerd/cloud-delete.workerd.test.ts` (real DO SQLite, real ChatRooms,
  real R2): wiped after the grace and not before; revive within the grace keeps it; the
  re-check catches a revive the entry missed; another user's room untouched; the internal
  path refused with a user header, idempotent without; retry after injected ChatRoom and
  R2 failures; bounded attempts; never repeats after success; survives the 30-day GC;
  children and grandchildren cascade; backfill; the kill switch.
- `apps/edge/src/index.test.ts`: `/chat2/:id/internal/wipe` is not routed.

- Orphan sweep: `apps/edge/test/workerd/orphan-sweep.workerd.test.ts` and
  `apps/edge/src/ops/orphan-sweep-core.test.ts`
  ([runbook §Tests](../operations/orphan-sweep.md#tests)). `wipeChatRoom` gained an optional
  quiet check (`x-cypher-wipe-quiet-since`, 409 `active`), which the deferred wipe does not
  send.

Not covered by a test: a push that arrives while the ChatRoom call is in flight (the
`blockConcurrencyWhile` re-check); the production subrequest budget.

## 5. For the orphan sweep

**Built** (same branch, after step 1): [orphan-sweep runbook](../operations/orphan-sweep.md),
`apps/edge/src/ops/`. It verifies each candidate through its own owner instead of comparing
against a global set: ChatRoom `meta.owner` (new Worker-internal `GET /internal/probe`) or the
`blob/` key's user → WorkOS memberships of any status ∪ the owner's TrustRoom subscribers
(`GET /internal/subscribers`) → each `reg1/{org}/{owner}` (`GET /internal/chats`). Only
`orphan` (owner's registries all read, chat neither live nor waiting for its wipe, idle 30
days) is ever deleted. The trigger is an operator endpoint behind the `ORPHAN_SWEEP_SECRET`
Worker secret. It is not a `workflow_dispatch`, because dry run → read → delete is interactive
and pages through cursors. The facts below are what it was built from.

The follow-up sweep finds garbage this path cannot reach: chats deleted before their
tombstones were purged, rooms of users who never connect again, rooms re-created by
stragglers, and rooms with no row anywhere.

**Enumerating users.** The Edge keeps **no index of users or RegistryRooms**. Sources:

- WorkOS (the `WORKOS_API_KEY` secret): users and their organization memberships give every
  room name `reg1/{orgId}/{userId}`; `REGISTRY_ROOMS.idFromName` maps it to the room.
- Cloudflare's REST API lists object ids per Durable Object namespace (RegistryRoom
  `94b9ece650784a6082d7e6daa438b84b`, ChatRoom `a7f5993fa4f043dcaa39af0bfca6fb02`). Ids are
  hex; names cannot be recovered from them, but `idFromString` reaches the object.
- R2 `backup/registry/{registryDoId}/latest.json` exists for every RegistryRoom that had at
  least one backup pass, and holds its full row table (live chat ids) as of its last
  dirty day. `backup/chat2/{chatRoomDoId}/` likewise lists ChatRooms that ever backed up.
- RegistryRoom `meta.self` = `reg1/{orgId}/{userId}` is set only on `/ws` with `org`;
  TrustRoom `subscribers` lists only rooms whose clients send the `trust` capability.
  Neither is complete.

A RegistryRoom has no internal endpoint that lists its live chat ids yet; the sweep needs
one (Worker-internal, like `/trust-head`).

**Key families, and what each is keyed by.**

| Family | Keyed by |
| --- | --- |
| ChatRoom DO | chat id → `idFromName("chat2/{chatId}")` |
| `backup/chat2/{doId}/latest.json` | ChatRoom **DO id** |
| `blob/{userId}/{chatId}/…` | **user id + chat id** |
| `backup/{chatId}/latest.loro` | **chat id** (no user: delete only with confirmed ownership) |
| `backup/registry/{doId}/latest.json` | RegistryRoom DO id (per user, not per chat) |

**Reusable code** (`apps/edge/src/chat/chat-wipe.ts`):

- `chatRoomName(chatId)`, `chatRoomId(ns, chatId)` — the route's `idFromName` mapping;
- `wipeChatRoom(ns, id, owner?)` — wipe one ChatRoom by DO id; without `owner` it skips
  the owner check (operator mode); returns `{ ok, owner }`, `{ foreign }` or `{ error }`;
- `deleteChatR2(bucket, { doId?, chatId?, userId?, legacy? })` — every R2 family above
  that the target names;
- `chatR2Keys` — the key shapes; `CHAT_WIPE_PATH`, `CHAT_WIPE_OWNER_HEADER`.

`ChatWipes` (`apps/edge/src/registry/chat-wipes.ts`) is per registry room; a sweep that
finds a tombstone without an entry can rely on the room's backfill or call the two
functions directly.
