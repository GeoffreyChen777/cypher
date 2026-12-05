# Orphan sweep: removing cloud data of chats nobody has

The deferred wipe ([cloud-delete §3](../design/cloud-delete.md#3-the-wipe)) handles chats
deleted from now on. The orphan sweep handles the garbage that came before it: ChatRooms and
R2 objects of chats deleted long ago (tombstones already purged), rooms whose chat row exists
nowhere, and rooms that stragglers re-created after a wipe. It runs inside the Worker, the
only place that reaches Durable Object storage, behind an operator endpoint. The owner drives
it from the Mac mini with `scripts/ops/orphan-sweep.py`. No `wrangler login` needed.

Dry run is the default and deletes nothing. Delete only acts on the orphans a dry run listed,
and checks each one again first.

## How it decides

```mermaid
flowchart LR
  C["candidate: R2 key or ChatRoom id"] --> O{"owner known?"}
  O -- no --> U["unverified"]
  O -- yes --> R{"all of the owner's registries read?"}
  R -- no --> U
  R -- yes --> K{"owned by another room-owning row?"}
  K -- "yes (memory store, archive)" --> L["live"]
  K -- no --> S{"chat in any of them"}
  S -- live --> L
  S -- "tombstone, wipe queued or will be" --> P["pending-wipe"]
  S -- "absent, or its wipe finished" --> I{"idle 30 days, no socket?"}
  I -- no --> U
  I -- yes --> X["orphan"]
```

- **Candidates** come from R2 listings, read page by page with a cursor: `backup/chat2/{doId}/`
  (one per ChatRoom that ever backed up), `blob/{userId}/{chatId}/…` and
  `backup/{chatId}/latest.loro`. ChatRoom ids can instead come from the Cloudflare API's
  object listing (`--chat2-source cf-api`), which also covers rooms that never backed up.
- **The owner** comes from the data itself: the ChatRoom's `meta.owner` (read via a
  Worker-internal probe), or the user segment of a `blob/` key. A retired `backup/{chatId}/`
  backup carries no user, so its owner is the owner of the chat's ChatRoom, and only when
  that room still has a backup. Probing a room that never existed would create it.
- **The owner's registries** are `reg1/{org}/{owner}` for every org from two sources: the
  owner's WorkOS memberships of any status (`active,inactive,pending`) and the registry rooms
  that subscribed to the owner's TrustRoom. Each registry answers a Worker-internal
  `GET /internal/chats` with its live and tombstoned chat ids, its `chat_wipes` states, and
  in `rooms` the doc ids its other room-owning rows own (see [the known set](#the-known-set)).
  A ChatRoom is matched by mapping each of those ids through `idFromName("chat2/{id}")` and
  `idFromName("e2e1/{id}")`, as routing does.
- **Every room-owning row counts.** A memory store's room, or its archive's, is `live`
  whatever the state of its `memoryStores` row, in every family. Only chats go through the
  live / tombstone / deferred-wipe rules.
- **Never set difference against a global list.** The Edge has no index of users, so the
  sweep never compares against "all live chats everywhere". A missed user or room can only
  make a candidate `unverified` or unlisted. It can never make one `orphan`.
- **Idle window** (default 30 days, 1–365): no open socket, and the newest log row,
  checkpoint, backup or R2 upload is older than the window. In delete mode the ChatRoom
  checks this again itself, inside the wipe (`x-cypher-wipe-quiet-since`), so a straggler
  that writes in the meantime keeps its room.

## The known set

More than chats sync through ChatRooms: every doc the engine syncs is a ChatRoom named after
its id, and every such doc belongs to one registry row. The table of which row kinds own
rooms, and which doc ids a row owns, is declared once in
[`protocol/vectors/room-owners-v1.json`](../../protocol/vectors/room-owners-v1.json) and
mirrored by the engine (`crates/proto/src/rooms.rs`) and the Edge
(`apps/edge/src/registry/room-owners.ts`), each tested against the file:

| Row kind | Doc ids a row owns | Lifecycle on the Edge |
| --- | --- | --- |
| `chats` | the chat id | live → tombstone → deferred wipe; the sweep reads `live`, `deleted`, `wipes` |
| `memoryStores` | the store id (`mem-u-…`, `mem-p-…`, `mem-w-…`, `mem-r-…`, `mem-rp-…`) and its archive, the store id cut to 120 characters + `-archive` | kept: live or tombstoned, the sweep never deletes its rooms |

Each doc id has two ChatRooms, `chat2/{id}` and `e2e1/{id}` (a memory store can be encrypted
like a chat). `GET /internal/chats` answers `{seq, rowCount, live, deleted, wipes,
backfilled, rooms}`; `rooms` is new and maps each kept kind to its doc ids, from live and
tombstoned rows alike. `live`, `deleted` and `wipes` still mean chats only.

**A new kind of row whose docs sync through ChatRooms goes into the table first.** The
engine's test lists every registry row kind it declares (`const KIND_…`) and fails until the
kind is in the file's `kinds` (it owns rooms) or `notRoomOwning` (it does not). The Edge's
test fails until its copy of the table matches the file. A room-owning kind left out would
read as orphans after the idle window.

## The categories

| Category | Meaning | Deleted? |
| --- | --- | --- |
| `orphan` | Owner known, every registry of theirs read, none has the chat live or waiting for its wipe, idle for the window | yes, by `delete`, after checking it again |
| `pending-wipe` | Tombstoned with a `pending` wipe entry, or with no entry in a registry that has not run its one-time backfill yet. The deferred wipe owns it. `delete` asks those registries to backfill, which is what their user's next request would do | no: the deferred wipe does it after its own 24 h grace |
| `live` | Some registry of the owner has the chat live, or a row of another room-owning kind (a memory store, live or tombstoned) owns the doc; the report's entry then carries `roomKind` | never |
| `unverified` | Could not be proved orphaned; the reason says why | never |

| `unverified` reason | What it means | What to do |
| --- | --- | --- |
| `orgs-error` | WorkOS or the TrustRoom did not answer (or `WORKOS_API_KEY` is unset) | If it is most of the run, fix it and dry-run again before deleting anything |
| `no-orgs` | The owner has no membership and no subscribed registry, typically a user deleted from WorkOS | Left alone. Deleting those needs a separate decision |
| `registry-error` | One of the owner's registries failed | Re-run later |
| `registry-reset` | A registry is empty but has an R2 backup: `/reset` and not re-seeded yet | Wait for the user's clients to re-seed |
| `no-owner` | The ChatRoom has no owner (empty, or after `/reset`) although a backup exists | Left alone |
| `recent-activity` | Not idle for the window, or has a socket open | Re-run later |
| `no-chat2-room` | A retired s2 backup whose chat has no chat2 room to name its owner | Left alone. Usually the oldest chats |
| `unknown-shape`, `malformed-key` | A key that is not one of the families' exact shapes | Left alone |
| `probe-error` | The ChatRoom probe failed | Re-run later |

`backup/chat2/` and `backup/registry/` are never taken for retired per-chat backups. Registry
backups (`backup/registry/…`) are per user and are not swept.

## Prerequisites

1. **The Worker with the sweep is deployed.** Merging to `main` runs
   `.github/workflows/deploy.yml` (`wrangler deploy` with the `CLOUDFLARE_API_TOKEN` repository
   secret). Wait for the run to finish green. The deferred wipe and its backfill ship in the
   same deploy. **The deployed Worker must know [the known set](#the-known-set)**: a Worker
   from before `cypher/sweep-rooms` reads only `chats` rows and lists every idle memory store
   room and archive room as an orphan. Never run `delete` with one.
2. **`WORKOS_API_KEY` is set on the Worker.** It already is: the `/auth/*` routes use it.
   Without it every candidate is `unverified (orgs-error)` and nothing can be deleted.
3. **The operator secret.** One command generates it, saves it to
   `~/Documents/cypher-keys/env/orphan-sweep.env` (mode 600) and installs it as the Worker
   secret `ORPHAN_SWEEP_SECRET`. It reads `CLOUDFLARE_API_TOKEN` from
   `~/Documents/cypher-keys/env/cypher-ci-secrets.env` and prints neither value:

   ```sh
   cd ~/Developer/cypher            # any checkout containing the merged sweep
   PATH=~/.local/node-v24.19.0/bin:$PATH python3 scripts/ops/orphan-sweep.py set-secret
   ```

   The same thing by hand, if preferred (nothing is echoed: each value goes from its file
   into a variable or a pipe):

   ```sh
   export CLOUDFLARE_API_TOKEN="$(sed -n 's/^\(export \)\{0,1\}CLOUDFLARE_API_TOKEN=//p' ~/Documents/cypher-keys/env/cypher-ci-secrets.env | tr -d "\"'")"
   umask 077; printf 'ORPHAN_SWEEP_SECRET=%s\n' "$(openssl rand -hex 32)" > ~/Documents/cypher-keys/env/orphan-sweep.env
   sed -n 's/^ORPHAN_SWEEP_SECRET=//p' ~/Documents/cypher-keys/env/orphan-sweep.env \
     | (cd apps/edge && npx wrangler secret put ORPHAN_SWEEP_SECRET)
   unset CLOUDFLARE_API_TOKEN
   ```

   `wrangler secret put` works with `CLOUDFLARE_API_TOKEN` in the environment, without a
   login, and puts the secret live in a new Worker version right away. Until the secret is
   set, every `/ops/orphan-sweep*` path answers 404, and the script says so. A secret shorter
   than 32 characters also leaves the route off.

## 1. Dry run

```sh
python3 scripts/ops/orphan-sweep.py dry-run
```

This runs the three families in order (`legacy`, `tool-blobs`, `chat2`), one call per
page, and prints each family's totals and the **run id**. Every page is written to R2 at
`ops/orphan-sweep/{runId}/{family}/{page}.json` and logged as one console line. Options:

- `--chat2-source cf-api`: take ChatRoom ids from the Cloudflare API
  (`GET /accounts/{account}/workers/durable_objects/namespaces/a7f5993fa4f043dcaa39af0bfca6fb02/objects`,
  objects with stored data only) instead of the R2 backup listing. This call runs **on the
  Mac mini, in the script**, with `CLOUDFLARE_API_TOKEN`. It needs the account permission
  *Workers Scripts: Read*, which the deploy token should have (not verified). The Worker
  never holds a Cloudflare API token.
- `--min-idle-days N` (default 30), `--limit N` (candidates per call), `--family F`
  (repeatable), `--run-id ID` (append to a run).

Each call stops after about 500 subrequests and hands back a cursor, so paging is safe at
any size. The Workers Paid limit is 1000 per invocation.

## 2. Read the report

```sh
python3 scripts/ops/orphan-sweep.py report RUN_ID            # totals per family and category
python3 scripts/ops/orphan-sweep.py show RUN_ID chat2 0      # one page in full
```

Per category: count, Durable Object bytes (the ChatRoom's SQLite `databaseSize`), R2
bytes and keys. `show` lists every orphan on the page with its id, owner, chat id (when
known), sizes, last activity, whether the room had an alarm armed, and the exact R2 keys
that `delete` would remove.

Check before deleting:

- **`unverified` reasons.** A large `orgs-error` count means WorkOS failed. Fix that and
  dry-run again. Never delete around it.
- **`live` count.** It should be about the number of chats and memory stores in use. A
  count near zero while orphans are large means the registries were not read properly. Stop
  there.
- **No `mem-` ids among the orphans.** `show` gives the chat id (doc id) where known; a
  `mem-…` one there means the Worker does not know the room-owner table. Stop there.
- **A few orphans from `show`.** Owners you recognise, `lastActivityAt` months old, no live
  chat of that owner among them.

## 3. Delete

```sh
python3 scripts/ops/orphan-sweep.py delete RUN_ID     # asks you to type the run id
```

The script walks every dry-run page of the run, `legacy` first and `chat2` last: a retired
backup finds its owner through the chat's ChatRoom, so the room must still exist. For each
listed orphan the Worker:

1. reads everything again: probe, owner's orgs, every registry, idle window measured from
   now;
2. keeps the orphan when anything changed (owner, a live or pending row, new activity, a
   failure), and records why;
3. otherwise deletes it:
   - **chat2**: `wipeChatRoom` on `idFromString(doId)` with the verified owner and the quiet
     check, which clears every table and the alarm, then deletes that room's
     `backup/chat2/{doId}/latest.json`;
   - **tool-blobs**: the listed keys that still exist;
   - **legacy**: the one `backup/{chatId}/latest.loro` key.

It also asks the registries named in the page's `backfill` list to queue their unqueued
tombstones (see `pending-wipe`). Results go to `…/{page}.delete.json`. `report` shows
deleted and kept counts per family. A dry run older than 7 days is refused; run a new one.

## 4. Verify

```sh
python3 scripts/ops/orphan-sweep.py dry-run                         # expect: orphan 0 in every family
python3 scripts/ops/orphan-sweep.py dry-run --chat2-source cf-api --family chat2
python3 scripts/ops/orphan-sweep.py report NEW_RUN_ID
```

- A fresh dry run lists no orphans. Exception: candidates that became idle since the
  first run, which the report dates.
- R2: the deleted backups no longer appear in the `chat2` listing. Bucket size drops in
  `CLOUDFLARE_API_TOKEN=… python3 scripts/ops/cf-usage.py` a day later, since R2 storage
  analytics lag about a day ([billing](cloudflare-billing.md#watching-the-bill)).
- Durable Objects: wiped rooms have no stored data, so they drop out of the Cloudflare
  API listing that `--chat2-source cf-api` reads. Stored bytes per namespace are on the
  dashboard (Workers → Durable Objects → ChatRoom → Metrics).
- Pending wipes: `GET /registry/{org}/stats` shows `chatWipes.pending` for a user's room.
  Those finish 24 h after the backfill.

## Kill switch and rollback

- **Off now:** `wrangler secret delete ORPHAN_SWEEP_SECRET` (in `apps/edge`, with
  `CLOUDFLARE_API_TOKEN` exported). Every sweep path answers 404 again. The deferred wipe
  has its own switch, `CHAT_WIPE_DISABLED = "true"`.
- **Deletes cannot be undone.** No copy is kept, which is why delete needs a listed and
  re-verified candidate. A chat wiped by mistake is recovered the way any revived chat is: a
  device that still holds it re-seeds the empty room on its next connect
  ([cloud-delete §2](../design/cloud-delete.md#tombstone-then-revive)). A deleted nightly
  backup is gone.
- Reports stay in R2 under `ops/orphan-sweep/`. They are a few KB per page; delete them
  when done if you like.

## Effect on the bill

The sweep removes stored data. It does not remove request traffic: an orphaned room that
nobody dials costs no requests.

- **Durable Object stored data** (SQLite-backed objects): Workers Paid includes 5 GB-month,
  then $0.20 per GB-month (pricing page; check it before quoting). The dry run's `orphan`
  `doBytes` total is exactly what wiping frees. Storage is a level, so the saving starts
  the day of the delete and is billed pro rata for the month. As long as total DO storage
  stays inside the 5 GB inclusion, the invoice does not change.
- **R2 storage** (`cypher-blobs`): 10 GB-month free, then $0.015 per GB-month. The `orphan`
  `r2Bytes` total is what is freed. The R2 free tier is shared with `cypher-releases`, which
  [already reached 86% of it once](cloudflare-billing.md#release-artifacts), so freeing
  `cypher-blobs` space is headroom there.
- **Alarms:** a ChatRoom arms one alarm only after a write, one day ahead, and does not
  re-arm when idle. Orphans idle for 30 days almost never hold one. `show` marks those that
  do (`alarm: true`). Wiping deletes the alarm, which saves that one billed request, not a
  recurring cost.
- **What the sweep itself costs:** per ChatRoom candidate one probe (one DO request), one
  request per registry of the owner (cached per call in a dry run, fresh per orphan in
  delete), one WorkOS call per owner, and in delete one wipe request. 10,000 rooms cost
  roughly 30–50k billed DO requests, about 3–5% of the monthly 1M inclusion
  ([DO cost](../design/do-cost.md)). R2 list calls are class A, heads class B, deletes are
  free.

## Residual risks, stated

- An owner **removed** from an org (membership deleted, not deactivated) whose registry
  there was never subscribed to their TrustRoom is not found. Its chats' rooms can be judged
  orphaned. That registry is unreachable without the membership, so no sidebar shows those
  chats. The 30-day idle window keeps any room still being written.
- A chat row in **another user's** registry is not looked up. Rooms are owner-only (403
  for anybody else), so no other user can read such a room anyway.
- Between the delete pass's registry re-check and the wipe there is a gap of milliseconds. A
  write to the room in that gap is caught by the room's own quiet check. A registry revive
  of a 30-day-idle chat in that gap is recoverable by re-seeding, as above.
- Probing creates an empty schema in a registry or TrustRoom that did not exist yet, for an
  (org, user) pair from WorkOS that never synced. That is a few KB, never rows.
- WorkOS is asked for `statuses=active,inactive,pending` in one comma-separated parameter.
  That form is not verified against the live API. If WorkOS rejects it, every owner comes
  back `orgs-error` and nothing is deleted, so check the dry run's reasons.

## Tests

- `apps/edge/test/workerd/orphan-sweep.workerd.test.ts` (real RegistryRooms, ChatRooms,
  TrustRooms, R2): a seeded scenario across six users. alice has two orgs, erin's
  registry is known only from her TrustRoom, carol's org lookup fails, dave has no org,
  frank's registry is reset. A dry run deletes nothing and its counts per family and
  reason are right; the run's report sums them. Delete removes exactly the orphans: rooms
  emptied with their alarms, the listed R2 keys gone. Live, pending-wipe and unverified data
  and other users' data stay. The unqueued tombstone gets queued, and a second dry run finds
  no orphans. A chat revived between dry run and delete, and a room written to in between,
  are kept. An idle owner's memory store rooms and archive rooms, of a live and of a
  tombstoned `memoryStores` row, come back `live` in `chat2` and `legacy` and survive a
  delete run, while an unknown room of the same owner is an orphan and is deleted; the
  registry's `/internal/chats` lists the stores' doc ids under `rooms`. An unverifiable
  candidate in a forged report is kept. A stale report is
  refused. Paging resumes under a small subrequest budget and a small page limit, without
  gaps or duplicates, and operator-supplied ids work. The endpoint answers 404 with no
  secret and 401 with a wrong one. The internal paths refuse requests that carry the user
  header.
- `apps/edge/src/ops/orphan-sweep-core.test.ts`: mode parsing (only `"delete"` deletes),
  limits, cursors, key parsing per family, the `backup/chat2/` and `backup/registry/`
  exclusion, resuming after a delimited prefix, registry merging (live anywhere wins,
  pending anywhere wins, a backfilled room's entry-less tombstone counts as gone),
  classification (kept rooms are `live` by doc id and by DO id), secret comparison, report
  aggregation.
- `apps/edge/src/registry/room-owners.test.ts` and
  `crates/proto/tests/room_owners_vectors.rs`: both tables match
  `protocol/vectors/room-owners-v1.json`, the doc ids per row, the engine's memory store and
  archive ids, and (Rust) every declared registry row kind is classified.
- `apps/edge/src/index.test.ts`: `/ops/orphan-sweep*` answers 404 while the secret is unset
  or short and 401 on a missing or wrong one, without reaching auth or a room. The internal
  paths `/chat2/:id/internal/probe`, `/registry/:org/internal/chats` and
  `/internal/backfill` are never routed. `/trust/internal/subscribers` is forwarded only
  with the user header, which the room refuses.
