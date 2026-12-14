# 0.4.11 "Too many open files" at startup: report

Branch `cypher/fd-burst`, from origin/main `04b9632b`. Commit only: nothing was
pushed, no PR, no tag, no version bump. Written 2026-12-09, about 20:40 UTC.

## Summary

- **Root cause confirmed, as the brief said.** Every boot, goal recovery opened
  every hosted chat's doc just to read its goal. Each open joined that chat's
  room, so every chat got a socket at the same moment.
  - In a unit-level `it` test, origin/main opens **300 of 300** goal-less
    chats at boot. With the fix it opens **0**.
  - Live, on a private dev engine with 300 chats under `ulimit -Sn 256`:
    - origin/main: **268 open files, 241 of them TCP to the Edge.** The first
      `Too many open files (os error 24)` came 0.5 s after start.
    - the fix: **34 open files, 2 TCP**, and no EMFILE.
- **All three items landed:**
  1. a read-only `DocHost::peek`, used by every scan over chats that only reads;
  2. a budget of 64 joined rooms. Chats someone is watching or running never
     wait.
  3. the open-file soft limit is raised at start: 256 → 10240 on macOS.
- **One more problem, found but not fixed:** when it runs out of files, the
  sync client's retry loop spins. See "Additional finding" below.

## Root cause (confirmed by reading the code and by reproducing it)

- `crates/engine/src/core.rs:208`: `EngineCore::assemble` calls
  `sessions.recover_goals()` on every boot.
- `recover_goals` (origin/main `crates/engine/src/session/engine/goal.rs:704`)
  loops over every chat hosted here that is not archived, and calls
  `self.doc_handle(&chat.id)` → `DocHost::open`. It then reads
  `handle.doc().goal()`, which is `None` for almost every chat.
- Each `DocHost::open` (`crates/engine/src/host/doc_host/open.rs:9`) does four
  things:
  - registers a handle;
  - installs the local feed;
  - calls `spawn_chat2_join` (`crates/engine/src/host/doc_host/chat2_sync.rs:55`).
    That starts one `ChatClient`, and with it one actor holding one WebSocket
    plus HTTPS pulls.
  - writes an initial snapshot for any chat that has no stored doc. The brief
    did not mention this: a boot on origin/main wrote a doc for every chat
    that lacked one.
- `evict_over_budget` (`crates/engine/src/host/doc_host/cache.rs`) never
  evicts a doc touched less than 30 s ago. On top of that, it only runs inside
  the next `open()`. So every socket opened in the burst stays open until a
  later open, at least 30 s on, trims the cache.
- `carry_over_pi_goals` (origin/main `goal.rs:764`) uses the same pattern. Its
  marker file is written only after the loop finishes, so a crash part-way
  through means it runs again on the next start. It runs from
  `EngineCore::set_pi_runtime`, and again on a Runtime reload.
- Reproduced exactly in a test and live (numbers below). Order matches the
  owner's log: joins come in the order `read_chats()` returns, which is by
  chat id.

## The fix

### 1. Root: read without opening (`18a4cfe4`, `bb4c4d73`)

- **`DocHost::peek(chat_id, |doc| …)`** (`crates/engine/src/host/doc_host/open.rs`)
  - If the chat's handle is already open, it reads that doc.
  - Otherwise it builds a throwaway doc from the stored snapshot (base +
    deltas, via `persist::import_stored`) and the outbox, the same way
    `open()` loads them.
  - It registers nothing, joins no room, starts no task and leaves the LRU
    alone.
  - It returns `None` when nothing is stored for the chat. It also returns
    `None` for a pre-chat2 doc that an online open would throw away (no goal
    can live in one: goals came after chat2).
- **`recover_goals`** peeks at each hosted chat and opens only the ones whose
  doc has a goal.
- **`carry_over_pi_goals`** peeks first and skips a chat that already has a
  goal or goal contract. `carry_over` opens only the chat it actually carries
  a goal into. A chat with no stored doc counts as having no goal, which is
  how `open()` saw it too.
- **`SessionsEngine::chat_goal`** reads through the same peek. This also
  stops `goal_badge` from opening a closed chat's doc: that is the PiSessionModes
  RPC (`crates/engine/src/rpc/pi.rs:292`, `:302`).
- **`Bots::clean_plan_bodies`** (`crates/engine/src/bots/work/bodies.rs`)
  runs at start and then hourly. It opened every workspace chat hosted here;
  now it peeks for orphaned plan bodies and opens a chat only when there is
  something to remove.

**Audit:** every loop over all chats, sessions or bots in `crates/engine/src`,
and every call to `doc_handle(` / `.open(`.

| Place | What it does | Result |
|---|---|---|
| `session/engine/goal.rs` `recover_goals`, `carry_over_pi_goals`, `chat_goal` | opened every chat | **changed** (peek) |
| `bots/work/bodies.rs` `clean_plan_bodies` | opened every hosted workspace chat, at boot and hourly | **changed** (peek) |
| `session/engine/recovery.rs:124` `recover_stale` | opens only chats with a stale running session | left (bounded) |
| `e2e/convert.rs:358` (scan) | reads rows only; `seed` opens only the row being converted | left |
| `e2e/convert.rs:826` | collects ids, opens nothing | left |
| `session/forks.rs:758` | reads rows only | left |
| `bots/work/host.rs:743` | reads rows only (`ChatTree`) | left |
| `bots/tools.rs:352`, `:479` `transcript` | rows; opens only a chat hosted on another device, one per tool call. Local chats go through `read_transcript`, which already reads without opening | left |
| `bots/topics/search.rs:157`, `memory/access.rs:467` | rows; transcripts via `read_transcript` | left |
| `bots/profile.rs:26`, `bots/index.rs:494`, `session/migrations.rs`, `host/local_import.rs`, `host/workspace_host/*`, `rpc/mutate.rs:62`, `rpc/uploads.rs:37` | rows only | left |
| `core.rs:303` (turn end), `core.rs:567` (host-relay nudge), `memory.rs`, `bots/notice.rs`, `bots/network/host.rs`, `bots/topics/*`, `host/doc_host/topics.rs` | open one chat for a specific event, or a bot's own chat (a handful) | left |

`read_transcript` (`crates/engine/src/host/doc_host.rs:762`) is an existing
reader of the same kind. It reads only the snapshot, not deltas or outbox. I
left it unchanged.

### 2. Guard: room budget (`5f3c02ca`)

New file: `crates/engine/src/host/doc_host/rooms.rs`. Changes in `doc_host.rs`,
`cache.rs`, `chat2_sync.rs` and `open.rs`.

- **The limit:** `ROOM_CAP = 64` joined or dialing rooms per DocHost.
- **Taking a slot:** a join takes a `RoomSlot` before it dials and keeps it on
  the handle (`ChatDocHandle::room_slot`) for as long as the joined client
  lives.
- **Giving it back.** The slot is released:
  - when the handle goes away;
  - on eviction and on `purge_chat`, explicitly and synchronously, so a pass
    sees the freed slot straight away and never evicts more than it needs to;
  - on a failed or timed-out dial;
  - in the e2e "Locked" (no key yet) wait;
  - when signed out;
  - when the client's event stream closes.
- **Who never waits:** a chat that is pinned, by the same test eviction uses
  (`DocHost::pinned`): a transcript watcher, a live writer (a run), or pending
  host commands. Such a chat takes a slot even past the cap. The cap only
  limits chats nobody is using.
- **The waiting chat** (`DocHost::wait_room_slot`):
  - keeps working locally. Its commits queue in `chat2_pending_local`, exactly
    as offline ones do, and the join drains them.
  - looks again when a slot frees (`Notify`), when its transcript gets a
    watcher (`watch_messages` now pokes `room_check`), and once a second
    (`ROOM_WAIT_RECHECK`). The once-a-second check catches a run starting or
    a command arriving, which give no signal.
  - asks for an eviction pass: `DocHost::evict(true)`, at most once a second
    in total, however many chats wait.
- **The eviction pass for a waiting join:**
  - also runs while the room budget is full (not only over WARM_DOC_CAP);
  - in that mode evicts only docs that hold a slot;
  - keeps every existing guard: never a doc touched in the last
    `EVICT_MIN_IDLE_MS` (30 s), never a pinned one, the atomic pins re-checked
    under the map lock.
  - So the open→attach guard against the orphaned-watcher bug is untouched. A
    doc opened less than 30 s ago is never torn down for a room; the waiter
    waits instead. The test `a_fresh_doc_keeps_its_room` covers this.
- **Logging:** reaching the cap logs one WARN per process:
  `chat room budget reached; chats nobody is watching or running wait for a room cap=64 chat=…`.

**A race found while testing (the fix is in the same commit):**
- What happened: the "live writer" pin is `Arc::strong_count(doc) > 1`.
  `open()` keeps its own `doc` reference until it returns, and
  `spawn_chat2_join` moved another one into the join task, held until the
  task was first polled. So the join's urgency check could see a brand-new
  idle doc as "a run is writing" and take a slot past the cap.
- How it showed: one run of the full lib suite (under load) failed
  `a_watched_chat_never_waits_behind_the_budget`, at "the idle chat waits".
- The fix:
  - `open()` drops its reference before the join is spawned;
  - the sink, which holds only a weak reference, is now built before the task
    is spawned, so the task never holds the doc.
- Since then: 5 full lib runs and 30 `doc_host::` loops, all clean.
- **Left in place:** the other `doc_arc()` holders (5 sites) can still make
  one join look urgent for an instant. That costs at most one extra room past
  the cap per such moment. It does not make anyone wait.

**Two known limits of the cap:**
- An evicted handle that someone still holds keeps its socket until that
  last reference drops, but no longer counts against the budget. This is
  brief and unchanged from today.
- Pinned chats can go past 64. That is deliberate.

### 3. Headroom: the open-file soft limit (`30089018`)

- **Where:** `apps/cypher/src/fd_limit.rs`, called from
  `apps/cypher/src/main.rs` right after logging starts. That is before any
  command runs, so before the engine dials anything and before gpui/Metal
  load.
- **One binary covers everything:** the desktop app, `cypher headless`, and
  the daemon (which runs `cypher headless`). There is no separate engine
  entry point.
- **What it sets:** soft `RLIMIT_NOFILE` = min(hard, 10240) on macOS
  (`OPEN_MAX`; this Mac's `kern.maxfilesperproc` is 10240 too), and
  min(hard, 65536) elsewhere. It never lowers the limit.
- **Logging:** `open-file limit raised old=256 new=10240` on success; a
  failure is a WARN, never fatal.
- **Children inherit the raised limit:** Pi, the Claude driver, terminals,
  and the commands agents run all now start with a soft limit of 10240, not
  256. `ulimit -n` inside a Cypher terminal will show 10240.

### Release note

- Added at the top of the release-notes draft, `next.md` (commit below); it became `docs/releases/0.4.12.md`.
- That file was the leftover draft from **before** 0.4.11; 0.4.11 shipped
  with its own `docs/releases/0.4.11.md`.
- I left the old draft as it was and added a comment saying whoever cuts the
  next release should drop it.

## Commits (on `cypher/fd-burst`, not pushed)

| sha | |
|---|---|
| `18a4cfe4` | Boot reads goals without opening every chat (peek, `recover_goals`, `carry_over_pi_goals`, `chat_goal`, the `it` test) |
| `30089018` | Raise the open-file soft limit at start (`fd_limit.rs` + its tests, call in `main.rs`) |
| `bb4c4d73` | Plan-body cleanup looks before it opens a workspace chat |
| `5f3c02ca` | A budget of 64 joined chat rooms per host (+ the strong-count race fix, 4 tests) |
| (last) | release note + this report |

## Tests

### Fail-before / pass-after (root fix)

- **New test:** `turns::goals::boot_opens_only_the_chats_that_have_a_goal`
  (`crates/engine/tests/it/turns/goals.rs`).
  - Setup: 300 hosted chats with no goal (every 10th with a stored doc), plus
    one chat with a paused goal. The engine is shut down and booted again.
  - It checks that no goal-less chat is open after boot, that the goal chat is
    open and still holds its goal, and that the carry-over scan also opens
    none.
- **On origin/main sources** (my src changes set aside, test only), the
  output was:
  ```
  test turns::goals::boot_opens_only_the_chats_that_have_a_goal ... FAILED
  boot opened 300 goal-less chats (each one a room join): ["idle-000", "idle-001", "idle-002", "idle-003", "idle-004"]…
  test result: FAILED. 0 passed; 1 failed
  ```
- **On the fix:** `turns::goals::` 14 passed, 0 failed, the new test
  included. The existing goal tests, chats with a goal included, stay green:
  `a_goal_survives_an_engine_restart`, `a_blocked_goal_still_asks_after_a_restart`,
  `a_pi_goal_goal_is_carried_over_paused`.
- **Not separately checked:** the carry-over assertion was added after the
  fail-before run, so it has no fail-before of its own. On origin/main, boot
  had already opened everything before the carry-over ran.

### Final runs (all outside the sandbox, final code)

| Suite | Passed | Failed | Ignored |
|---|---|---|---|
| `cypher-engine` lib | 533 | 0 | 2 |
| `cypher-engine` `it` | 431 | 0 | 5 |
| `cypher` bin | 38 | 0 | 0 |
| `cypher` `development_profile` | 6 | 0 | 0 |

- `cargo clippy -p cypher-engine -p cypher --all-targets -- -D warnings`:
  clean. It first flagged two redundant `as u64` casts in `fd_limit.rs`;
  those are fixed in `30089018`.
- `cargo fmt --check` for both: clean.
- **New tests:**
  - **Room budget** (`crates/engine/src/host/doc_host/rooms.rs`):
    - `a_waiting_join_gets_the_room_of_an_evicted_idle_doc`: only the oldest
      idle doc goes, and what the waiter wrote meanwhile is kept;
    - `a_fresh_doc_keeps_its_room`: the 30 s guard;
    - `a_watched_chat_never_waits_behind_the_budget`: watched chats join past
      the cap, and a waiting chat joins the moment it is watched;
    - `purge_frees_the_slot`.
    - All 4 fail with the cap disabled (mutation check:
      `urgent || used < cap || true`).
  - **Open-file limit** (`apps/cypher/src/fd_limit.rs`):
    `raises_toward_the_hard_limit_but_never_past_the_ceiling`, and
    `raises_this_processes_soft_limit` (in-process: from 256, raised to
    min(hard, ceiling), and a second call finds it already there).
- **`cypher-sync` tests were not run:** the crate is untouched. The cap lives
  in the engine's DocHost.

### Failures seen along the way

- **New test, fixed:** `a_watched_chat_never_waits_behind_the_budget` failed
  once in the first full lib run. It was a real race in my code, described
  above and fixed.
- **Not mine, not investigated:** in one of 6 repeated lib runs,
  `auth::tests::refresh_invalid_grant_signs_out_and_removes_session`,
  `refresh_with_explicit_null_clears_the_avatar` and
  `refresh_with_user_metadata_replaces_the_avatar_and_emits` failed with
  `assertion failed: result.is_ok()` (`crates/engine/src/auth/tests.rs:579`,
  `:792`, `:737`).
  - That run took 16 s against the usual 5 s.
  - The tests use a local mock edge, and the code is untouched by this
    branch.
  - The other 5 runs and the final run passed. I did not find the cause, so
    this is an open flake for the "no flakes" list, not something to excuse.

## Live check (private dev engine, `ulimit -Sn 256`)

**Setup**
- **Edge:** my own `wrangler dev` (AUTH_MODE=dev) on 127.0.0.1:27699, with its
  state and config under `target/fdlive/` in this worktree. Not production,
  and not the shared 27640 Edge.
- **Engine:** headless, profile `development`, data dir
  `~/.cypher-development/dev-engine-fdburst`, bearer `fdburst@fd-org`, mock
  harness. Launcher: `target/fdlive/run-engine.sh <binary> <soft-limit> <out>`.
- **Chats:** 300 created through `rpc_probe Mutate createChat` with this
  device as host, so each has a stored doc.
- **Binaries:**
  - `target/fdlive/cypher-main` (origin/main) and `target/fdlive/cypher-fix`;
    both builds use `--features development`.
  - Checked by their strings: only the fix contains `open-file limit raised`
    and `chat room budget reached`.

**Results**

| Run | Room joins at boot | Open files (`lsof -p`) | TCP | EMFILE |
|---|---|---|---|---|
| origin/main, soft limit 256 | **300** | **268** | **241**, all to the Edge | first at +0.5 s; **1,948,766** "Too many open files" lines in ~15 s (438 MB of stdout) |
| fix, soft limit 256 (raised to 10240 at start) | **0** | **34** | **2** (registry + device room) | 0 |
| fix, then 100 new chats created back to back | 64 joined; the cap WARN once | 98 | **66** | 0 |
| same, ~30 s later | all 100 joined: the 36 waiters joined at +30 s, as the idle ones aged past the guard | 61 | 29 | 0 |

- While seeding on the fixed binary (300 creates back to back), the budget
  also held at exactly 64 joins, with the WARN logged once.
- The only WARN or ERROR in the fixed engine's log was the budget line.
- origin/main's numbers match the owner's (254 fds, 222 TCP to the Edge).

## Additional finding (not fixed): failing dials spin when out of files

Under EMFILE, origin/main logged roughly 100,000
`chat2 dial failed; backing off` lines a second.

- **Where:** `crates/sync/src/chat_client/actor.rs`, the reconnect loop:
  - the wait between dials is `wait_backoff` (around line 347);
  - a failed dial is handled around line 190.
- **Why the backoff does not hold:** `wait_backoff` ends early on
  `wake`/`online`. The `online` event is any sibling dial succeeding, and it
  also resets the backoff (`Waited::Woke`).
- **What happens out of files:** every socket that does manage to connect
  wakes all the failing actors at once. They redial immediately, fail, and
  open and close fds again. A failed HTTPS sync can also end a wait through
  `http_sync_rx` (`Waited::Nudge`).
- **Effect:**
  - fds churn constantly at the limit, which plausibly explains Metal's
    library load failing with EMFILE in the owner's crashes;
  - logs grow at tens of MB a second.
- **Why I left it:** with the root fix, the cap and a limit of 10240, the
  engine no longer gets into that state. Changing the sync crate's
  reconnect-on-sibling-success behaviour is a separate decision with its own
  risks.
- **Suggested direction:**
  - do not reset backoff on a sibling's success when this dial failed for a
    local reason (EMFILE / ENFILE);
  - rate-limit that warning.

## What was NOT verified

- **The desktop UI process (headed app) was not run.** The live check ran
  only the headless engine (dev mode runs the engine separately). The raise
  is in `main()` before either starts, and its log line was seen in the
  engine. The Metal crash itself was not reproduced, before or after.
- **Production Edge, Linux, and an encrypted (`e2e1`) chat** were not
  exercised under the cap. e2e goes through the same join loop; the Locked
  path gives its slot back.
- **Goal recovery of a chat that has a goal** was not checked live, only in
  tests (`it`).
- **A watched or running chat getting past a full budget** was not checked
  live, only in the unit tests. The live burst was idle chats only.
- **The brief's facts about the owner's machine and the Mac mini's
  `~/.cypher/logs`:** I did not read those logs, and I did not touch
  `~/.cypher`.
- **iOS:** not affected, not checked.

## Leftovers (nothing is running)

- **Stopped processes:** both dev engines (pids 46311 and 48412; the seeding
  engine 45069) and my wrangler (42851, 42853, with its workerd children).
  `ps` shows none of them.
- **Dev data dir:** `~/.cypher-development/dev-engine-fdburst`, about 340 MB.
  Most of it is `logs/cypher-headless.log.old` (343 MB), from origin/main's
  EMFILE run. It holds 400 test chats; the registry lives in my local
  wrangler state.
- **`target/fdlive/`** in this worktree, about 510 MB:
  - the two binaries;
  - the wrangler state and config;
  - the `lsof` captures `main-lsof.txt`, `fix-lsof.txt`,
    `fix-burst-lsof.txt` and `fix-after-lsof.txt`;
  - `fix-engine.out`, `main-engine.head.txt` (the first 3000 lines of the
    main run) and `main-summary.txt`;
  - `run-engine.sh`.
- **`apps/edge/node_modules`** in this worktree: an APFS clone of the main
  checkout's (ignored by git, takes almost no space).
- **`target/`:** an APFS clone of `cypher-notice-once/target`, plus the test
  logs `target/t-*.log` and `target/f-*.log`.

## Where the brief was wrong

- **"Add a short entry to `next.md` in `docs/releases/` (create it if missing)".**
  It was not missing, but it is the stale draft for the release after 0.4.10.
  0.4.11 shipped with its own `docs/releases/0.4.11.md` and nobody removed
  `next.md`. I added my entry on top, with a comment; the stale part should
  be dropped.
- **"Run the touched crates' tests (`cypher-engine`, `cypher-sync`, …)".**
  `cypher-sync` is not touched. The fix does not need it (the budget sits in
  the engine's DocHost), so its tests were not run.
- **"in the headless engine/daemon entry point if separate".** It is not
  separate: `apps/cypher/src/main.rs` is the single entry point for the app,
  `headless` and `daemon`, so one call covers all of them.
- **What the brief left out about `open()`:**
  - it also writes an initial snapshot for every chat that has none, so the
    boot scan wrote a doc row per such chat;
  - the burst does not end after 30 s by itself. Eviction only runs inside a
    later `open()`, so the sockets stay until something opens another chat
    after the guard expires.
- **The root cause was not the whole story of the crash.** The fd churn that
  hit Metal is amplified by the sync actor's retry loop, which keeps redialing
  at the limit (see "Additional finding"). The brief attributed the UI crash
  to the exhaustion alone. That is true as far as it goes, but the spinning
  retry loop is what keeps the process pinned at the limit instead of
  settling.
- **"`carry_over_pi_goals` … runs once per host until its marker file is
  written".** True. The brief left out that it runs from `set_pi_runtime`
  twice: once directly, and once more from the Runtime-reload hook after a
  Runtime install.
- **The brief's audit list** ("e2e/convert.rs, session/forks.rs,
  bots/work/host.rs, bots/tools.rs, memory, topics, notices, workspace host")
  mostly names loops that read registry rows and open no doc.
  - The one other loop that opened every hosted workspace chat at boot was
    `bots/work/bodies.rs` `clean_plan_bodies`, which the list did not name.
  - The one read-only opener reachable from an RPC was `chat_goal` /
    `goal_badge`.
- All the code locations and line numbers in the brief were correct for
  `04b9632b`.
