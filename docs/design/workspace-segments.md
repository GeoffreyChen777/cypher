# Workspace chat in topics: segments, state digest, decisions, lazy history, search

Status: **design only** (step 1 of the plan "Workspace chat in segments", 2026-11-28, branch
`cypher/runtime-refactor-segments`). Nothing here is built. Step 2 (engine) and step 3
(desktop + iOS clients) build from it in parallel; §12 is the contract between them.

A workspace's own chat is the one place its owner talks to it, and it never ends. On the
owner's Mac after two weeks the native-mllm workspace chat doc is about **8.7 MB** and the
cypher one about **3.4 MB**, still growing. That is three problems:

- **(a) model context.** The agent drags one session through weeks; Pi or Claude Code
  compacts it again and again, each compaction loses detail, and every turn costs more.
- **(b) storage and sync.** Every device loads and syncs the whole doc: a phone fetches an
  8.7 MB checkpoint, every desktop keeps it warm, every written day backs it up whole.
- **(c) finding a past decision.** The owner scrolls weeks of chat to find what was agreed.

The chat stays the one entry point, but it is cut into **topics** (the design's
"segments"). Each topic is its own chat doc. A topic starts with a **state digest** the
engine builds from structured data; the owner's **decisions** become records every later
topic carries; older topics are folded summary cards, loaded only when opened; a history
search reaches all of them. Closed topics are immutable and individually addressable, so the
next plan (encryption at rest of closed topics) can build on them.

Naming: the UI and the code say **topic** (`BotSegment` is the one exception, for the
record kind). The codebase already uses "segment" for a streamed assistant entry
(`crates/doc/src/schema/segment_writer.rs`, `SegmentWriter`), and the two must not be
confused in code review.

## 0. Decided defaults

Each has an owner override in §15.

| # | Decision | Default |
|---|---|---|
| D1 | What a topic is | A chat of its own (chat row + chat2 room + doc), marked as the workspace's chat while current, re-marked `thread: segment` when closed |
| D2 | When a topic closes | Owner quiet for **6 h** (and the topic has ≥ 4 owner messages or ≥ 64 KiB); doc ≥ **1 MiB** and the chat quiet 15 min; doc ≥ **4 MiB** at the next turn end; the owner's `/topic` (or the New topic button) |
| D3 | Never closes while | a run is in flight, a command is pending, or the chat asks the owner something |
| D4 | The index | Registry rows of a new kind `botSegments`, one per topic, written only by the workspace's host; `Bot.chatId` names the current topic |
| D5 | The digest | Built by the engine from rows: a **frozen block** in the system prompt (built when the topic opens) and a **per-turn block** ahead of a turn's prompt, only when what it says changed |
| D6 | Decisions | Registry rows `botDecisions`; recorded by the agent's `record_decision` (in the turn) and by the topic's close pass; each must quote the owner's own words, verified by the engine; owner edits and undoes them |
| D7 | Summaries | A hidden close pass per topic on the memory-pass machinery: title ≤ 120, summary ≤ 1,500 chars, missed decisions; engine fallback after 3 failures |
| D8 | Model context | Digest + current topic only; `search_history` / `read_history` reach every topic; a fresh Pi session or Claude Code session per topic by construction (new chat) |
| D9 | Clients | One timeline: earlier topics as folded cards above the current one, opened on demand; a history search; a Decisions page; nothing new in accent colour |
| D10 | Migration | Logical, not a copy: an existing long chat is sealed as one closed doc whose idle-gap ranges become topics in the index; a fresh chat becomes the current topic. Automatic on the host, idempotent, resumable |
| D11 | Shipped clients | Follow `Bot.chatId` to the current topic and see it fully; earlier topics are invisible to them (unknown thread kind) until they update |
| D12 | Edge | No Worker change |

## 1. What exists today (facts this design relies on)

- **The workspace chat** is an ordinary chat row with `bot: BotChat {botId, origin: owner,
  thread: main}` (`crates/proto/src/bot.rs`), named by `Bot.chatId` and hosted on
  `Bot.hostDeviceId`. Its doc syncs through ChatRoom `chat2/{chatId}`
  ([chat2 sync](chat2-sync.md)). Hidden threads (plan work, routines, peers, routine
  sessions) are other chats with the same marker and another `thread` kind
  (`BotThread`, `crates/proto/src/bot_records.rs`). A thread kind a client doesn't know
  decodes as `Unknown`, "shown nowhere, does nothing", in Rust and Swift
  (`apps/ios/Cypher/Bots/BotModels.swift`), and the Edge's notification model treats it as
  hidden (`apps/edge/src/notifications/notifications-model.ts`).
- **Both shipped clients follow `Bot.chatId`.** iOS shows `SessionView(chatId: bot.chatId)`
  with `.id(bot.chatId)` (`apps/ios/Cypher/Bots/Chat/BotView.swift`); the desktop's
  `sync_board` re-binds the Botboard slot when the bot's `chat_id` changes, once the chat row
  is listed (`crates/ui/src/shell/bots.rs`). `RegistryDoc::update_bot` never writes `chatId`
  (`crates/doc/src/registry.rs`), so no client can write it back.
- **Plans** are `botWork` rows; a plan's long text lives in `planBodies[workId]` of the doc
  of `work.chatId` ([plan body](plan-body.md)); desktop finds a plan card by
  `work.chat_id == chat_id` and the tool call id (`crates/ui/src/transcript/bot_plan.rs`).
- **Posts** (routine results, plan ends) are `MessagePart::Post` entries the host writes
  into `Bot.chatId`'s doc (`crates/engine/src/bots/notice.rs` `post_entry`); an unknown
  `BotPost` kind renders as plain text on both shipped clients.
- **History.** `search_history` / `read_history` (`crates/engine/src/bots/history.rs`) run
  over the FTS index (`crates/engine/src/bots/index.rs`); a workspace reader already sees
  every bot-marked chat of its workspace with `is_bot_thread()` and a non-peer origin
  (`History::Workspace`, `crates/engine/src/memory/access.rs`), so closed topics are reached
  without widening anything.
- **Memory passes** (`crates/engine/src/memory/passes.rs`) are hidden chats marked
  `Chat.memory` (`MemoryChat`), run unattended with a narrow tool list, queued with
  `DocHost::queue_agent_command` (author `memory`), settled through `Bots::run_outcome`,
  token use from the taint tracker. `crates/engine/src/bots/memory/host.rs` is the routine
  scheduler, not consolidation.
- **Chat creation by copy** exists for forks (`crates/engine/src/session/forks.rs`:
  `open_ephemeral` → `push_message` → `prepare_promotion` → row → `finish_promotion`), and
  the D7 handoff brief renders turns verbatim with tool chips
  (`crates/engine/src/session/native.rs` `brief_turns`).
- **Per-turn hidden context** exists: a Run's `agent_prompt` is what the agent receives
  while the doc shows the typed prompt (`crates/engine/src/host/doc_host/commands.rs`, where
  the goal contract is wrapped in the same way).
- **Draining.** `DocHost::hold_commands` / `release_commands`
  (`crates/engine/src/host/doc_host/migration.rs`) pause a chat's command drain.
- **Deletion.** `RegistryDoc::delete_bot` tombstones every chat whose marker names the bot,
  on every shipped engine too; each tombstone gets its ChatRoom and R2 objects wiped after
  24 h ([cloud delete](cloud-delete.md)).
- **Commands** are signed bound to their chat id (`command_signing_bytes(chat_id, …)`,
  `crates/doc/src/command_auth.rs`), so a command can't be moved verbatim to another chat.
- **Grants** a Pi chat earns ("allow for this chat") are custom entries in its Pi session
  file tagged with its chat id (`pi-runtime/policy/grants.ts`); a fresh session has none.
- **Registry** ids allow `[A-Za-z0-9_.:@/-]`, kinds `^[a-z][a-zA-Z0-9]{0,31}$`, an op at
  most 16 Ki (`apps/edge/src/registry/registry-core.ts`, [registry sync](registry-sync.md)).

## 2. Thresholds, from the measured sizes

Two weeks: native-mllm 8.7 MB ≈ **620 KB a day**, cypher 3.4 MB ≈ **240 KB a day**. The
owner works most days with breaks shorter than a few hours and stops overnight.

- **Idle 6 h.** Longer than a meal, a meeting or a commute, shorter than a night. With it
  a working day is one topic: about 250–620 KB, and 10–14 topics per workspace per two
  weeks. Measured over owner messages only (§3.1): routine posts and plan results landing
  overnight don't keep yesterday open.
- **Minimum for an idle close: 4 owner messages or 64 KiB.** A day with one "status?"
  stays part of the open topic instead of becoming a card and a summary pass of its own.
- **Soft size 1 MiB, closed once the chat is quiet 15 min.** 1.6× native-mllm's average
  day, 4× cypher's: only an unusually heavy day reaches it, and the cut waits for a pause
  so it never lands mid-exchange. 1 MiB is also where the chat2 design starts to hurt a
  phone (one checkpoint fetch and import) and, by rough estimate (unverified: a doc byte is
  not a token), about one model context of visible conversation, after which Pi and Claude
  Code compact anyway.
- **Hard size 4 MiB, closed at the next turn end** even without a pause, with the last
  three turns carried verbatim (§5.3). Native-mllm's average rate needs 6.5 days to get
  there, so this only catches a runaway (a loop posting results).

Step 2 logs every close (`bytes`, `entries`, `ownerMessages`, reason) so the owner can
tune with real numbers; the migration's dry run (§9.5) prints the same for the existing
chats before anything is written.

## 3. Topics

### 3.1 Terms

- **Owner message**: a `user` entry of the doc whose command has no `author`
  (`SessionCommandEntry::author`) and whose id doesn't start with `bot-event-`; in a legacy
  doc whose ledger no longer has the command, any `user` entry not starting with
  `bot-event-`.
- **Quiet**: no run in flight, no pending command in the doc's ledger, no open question
  (input part unresolved, `AwaitingInput`), for the stated time.
- **Current topic**: the chat `Bot.chatId` names; its index row is `open`.

### 3.2 When a topic closes

| Trigger | Condition | When it acts |
|---|---|---|
| Idle | last owner message ≥ `Bot.topics.idleMinutes` (default 360) ago, quiet, ≥ 4 owner messages or ≥ 64 KiB | by the host's topics tick (every 60 s, and on session status changes) |
| Size, soft | doc ≥ 1 MiB (`SOFT_BYTES`), quiet ≥ 15 min | same tick |
| Size, hard | doc ≥ 4 MiB (`HARD_BYTES`) | right after the turn that crossed it ends, once no command is pending and nothing is asked |
| Owner | `/topic [first message]` sent in the current topic, or the New topic button (which sends `/topic`) | at once when quiet; after the running turn ends when a run is in flight; refused while the chat asks the owner something |

`Bot.topics.idleMinutes = 0` turns the idle trigger off; size and owner triggers stay.

`/topic` is an engine-run command (its row: §13.1; [commands](commands.md) §2.6): like every one it
leaves the typed `/topic …` and its one-line reply ("Started a new topic.") in the topic it
was sent in, which is that topic's last exchange; the command being handled doesn't count
as a pending command for the quiet check. Text after `/topic` becomes the new topic's
first owner message, queued there the way a forwarded send is (§3.5).

### 3.3 Edge cases

- **A run in flight** is never cut: idle and size wait for quiet; the hard cap waits for the
  turn's end; `/topic` during a run answers with a notice "New topic after this turn" and
  acts when the turn ends (steers sent meanwhile still reach the running turn, in the old
  topic).
- **A question open in the workspace chat** (ask_user, a permission dialog): no rollover of
  any kind. `/topic` is refused with "Answer or stop the open question first." A question
  left open forever keeps the topic open; that is the owner's to resolve.
- **Questions in other threads** (a plan worker or routine asking, approvals, reviews) are
  untouched: they live in their own chats and in Needs you, and the digest lists them.
- **A send that lands in a closed topic** (a phone that was offline, a device that hasn't
  seen the new `Bot.chatId` yet, a shipped client in the seconds of the switch) is
  **forwarded** by the host (§3.5).
- **Replies to a message in a closed topic.** A closed topic is read-only in every new
  client: no composer. Quoting or commenting on its text (the Comment feature) puts the
  quote into the current topic's composer, with a reference to the closed topic, so the
  agent gets the quote verbatim and can `read_history` around it.
- **Late answers and job ends** (a peer's late reply, a plan's end, a routine's post) go to
  `Bot.chatId` as today, so they land in the current topic. Their texts already carry what
  they answer; the digest names the plan or routine.
- **Goals** are refused in workspace chats (`REFUSED_COMMANDS`, `crates/engine/src/bots.rs`),
  so no goal state crosses a rollover.

### 3.4 The rollover, step by step

Under a per-workspace lock (one rollover at a time), on the host. Every step is idempotent
and the host-local progress file `<device root>/topics/<botId>.json` plus the rows say
where a killed engine resumes.

```mermaid
sequenceDiagram
  participant H as host engine
  participant X as closing topic (doc X)
  participant R as registry
  participant Y as new topic (doc Y)
  H->>X: hold_commands(X); re-check quiet and no pending commands
  H->>R: X's index row: state closing, next = Y (Y's id minted here, saved in the progress file)
  H->>Y: open_ephemeral(Y): topic post; planBodies of live plans
  H->>Y: prepare_promotion(Y)
  H->>R: one batch: Y's chat row (marker main) and index row (open), Bot.chatId = Y, X's marker thread segment, X's row closed with seal, live plans' chatId = Y
  H->>Y: finish_promotion(Y) (joins chat2)
  H->>X: final checkpoint at the seal; release_commands(X) (later sends are forwarded)
  H->>H: stop X's parked runtime process; queue X's close pass
```

1. **Hold and re-check.** `hold_commands(X)`; re-check the trigger's condition and that X
   has no pending command. Anything else: release, try at the next tick.
2. **Mark closing.** Mint Y's id (`new_id()`), write it to the progress file, then X's index
   row `state: closing, next: Y`. A resumed rollover reuses Y's id from either.
3. **Build Y ephemeral** (`DocHost::open_ephemeral(Y)`):
   - the **topic post**: one `MessagePart::Post {id: "topic-<Y>", text, from: BotPost::Topic
     {segmentId: Y, prevSegmentId: X, reason}}` entry, role `assistant`, written as routine
     posts are. Its `text` is for shipped clients only: "New topic. The earlier
     conversation is in this workspace's history; the latest Cypher shows it here." New
     clients draw the divider instead (§8.2). It never starts a turn, never marks the chat
     unread (`last_seen_at` at birth ≥ its time) and never notifies.
   - **live plans' bodies**: for every `botWork` of the workspace with `chatId == X` that
     is not settled (proposed, approved, running), copy `planBodies[workId]` from X to Y.
   - `prepare_promotion(Y)` persists the snapshot first, as forks do.
4. **One registry batch** (`WorkspaceHost::mutate`):
   - Y's chat row: X's `cwd`, `config` (harness, model, thinking, model options incl. Fast
     mode, sandbox level), `spaceId`, `roomGen: 2`, `bot: {botId, origin: owner}` (thread
     `main`), title = the workspace name, `harnessSessionId: null` (a fresh session),
     `lastSeenAt = createdAt = now`;
   - Y's index row: `seq = X.seq + 1`, `state: open`, `reason`, `prev: X`, `openedAt`;
   - `bots/<id>.chatId = Y` (host-only field, §4.3);
   - X's chat row: `bot.thread = {kind: "segment"}`;
   - X's index row: `state: closed`, `closedAt`, counts, `seal`, `summaryState: pending`;
   - each live plan of step 3: `chatId = Y` (host-owned field, `edit_work`).
5. `finish_promotion(Y)`: the handle flips and Y joins its room.
6. **Seal X**: post a final checkpoint covering every row of X's room (the host already
   posts checkpoints, `crates/engine/src/host/doc_host/chat2_sync.rs`); record its
   `checkpointSeq` in X's `seal`. `release_commands(X)`.
7. Stop X's parked Pi process or Claude driver (it would only be reaped after the 30 min
   `SESSION_IDLE`), and queue X's close pass (§7.4).
8. Delete the progress file.

Resume rules: index row `closing` and no Y chat row → redo 3–8 with the saved Y (purge a
partial ephemeral Y first; it was never published). Y's row present but X's row still
`closing` → redo 4 (the batch is idempotent upserts) and 5–8. X `closed` with no
`seal.checkpointSeq` → redo 6–8. `summaryState: pending` with no pass → the pass host
picks it up (§7.4).

### 3.5 Forwarding a send that lands in a closed topic

The host's drain of a closed topic (a chat whose index row is `closed`) evaluates commands
as today (signature, TTL, dedupe), then instead of executing:

| Command | What the host does |
|---|---|
| `Run`, `Steer` (no author: a person sent it) | queues it in the **current** topic as a `Run` with the same prompt, attachments, comments and message id, `issuedBy` = the host, signed by the host, `author: None`, and the new signed field `forwardedFrom: {chatId: X, commandId}`; marks the original `applied` with resolution "Sent in the current topic". The permission check counts it as the owner's words (`crates/engine/src/host/doc_host/owner_words.rs`), because the host forwards only a command whose signature verified in X and that no agent wrote |
| `Run`, `Steer` with an `author` | rejected: "This topic is closed." (no agent writes to a closed topic; a straggler from before the rollover is dropped) |
| `Interrupt` | applied, nothing to stop |
| `RespondInput` | rejected: "This question was already settled." (a topic never closes with a question open) |

Attachments: the forwarded Run carries the original's `pendingAttachments`; the host
resolves their seals from X's `sealedAttachments` and writes them into Y's before queueing,
so the upload isn't asked for again.

### 3.6 What a new topic carries over

| Carried | How |
|---|---|
| Chat settings | the whole `ChatConfig` (§3.4 step 4); step 2 audits every host-local per-chat setting keyed by chat id (translation, `/explain`, `/scripts` state, the permission level file) and copies the settings, never run state |
| Chat grants ("allow for this chat") | the engine writes the closing topic's live chat grants (Pi: `cypher-permissions.grant` minus `.revoke` entries tagged with X, read from X's session file; Claude: X's policy sidecar) to `<device root>/topics/<Y>.grants.json` and passes it to Y's first run as `CYPHER_PERMISSION_SEED`; `pi-runtime/policy/grants.ts` imports a seed once into a session that has no grant entries, re-tagged with Y. Needs a Runtime release; with an older Runtime the seed is ignored and the owner may be asked again once per topic (§15 Q10) |
| Live plans | `chatId` and `planBodies` move to Y (§3.4); settled plans stay in X with their bodies, as history |
| The model's continuity | the digest (§5); after a size or owner rollover also the last three turns of X verbatim on Y's first turn (§5.3) |
| Not carried | the runtime session (fresh by design), the memory taint of the last run (it lasts until the chat's next run anyway), once/task grants |

## 4. Storage: one chat per topic, and the index

### 4.1 A topic is a chat

Each topic is a chat row plus its chat2 room `chat2/{chatId}` plus its Loro doc, exactly as
a workspace chat is today. Nothing about the Edge or the wire is new: the room stores
opaque rows, the doc is a normal session doc, and devices that open it do so through the
existing paths. Consequences, all for free:

- **Fresh runtime session per topic** (§7): a new chat row has no `harnessSessionId`.
- **Search** (§7.3): the index already holds bot-marked chats of the workspace.
- **Deletion**: deleting the workspace tombstones every chat whose marker names it, even on
  a shipped engine (`RegistryDoc::delete_bot`), and each tombstone's room and R2 objects are
  wiped after 24 h by the existing `chat_wipes` ([cloud delete](cloud-delete.md)). Step 2
  adds the two new record kinds to `delete_bot`, and a sweep in which any current engine
  deletes `botSegments`/`botDecisions` rows whose `bots` row is gone (a shipped engine
  deleting the workspace leaves them).
- **Closed topics are hidden on shipped clients**: their marker's thread kind `segment` is
  `Unknown` there.

### 4.2 The index: `botSegments` rows

One registry row per topic, kind `botSegments`, written **only by the workspace's host**
(no owner fields). Row id = the topic id: the chat id for a topic that is a whole doc,
`<chatId>:<n>` for a range of a legacy doc (§9; `:` is a valid registry id character and
not a valid room id, so a range id can never be dialled as a room). The schema is
`BotSegment` in §12.1. A row is about 0.5 KB, about 2.2 KB with a full summary.

Why the registry: every device already syncs it, it is per-field LWW with a single writer
here, it is what the clients' Botboard already reads (`WatchBotRecords`), and it reaches a
phone without opening any doc. A separate index doc would add a room and a socket per
workspace for less than this. Its cost: about 250 topics a year for a daily-active
workspace, ≈ 0.55 MB of rows a year, held by every device. The encryption plan can move
summaries older than a horizon into cold storage if that grows (§15 Q8).

`Bot.chatId` is the index's head: the current topic. Its doc comment changes from "fixed
at creation" to "the current topic; written only by the host at a rollover".

### 4.3 Sealed and immutable

When a topic closes the host records `seal: {version, checkpointSeq, bytes, at}`:
`version` is the doc's Loro frontiers (hex, as `doc::version_hex` writes them) at the
close. From then on:

- the host writes nothing to the doc's content: no entry, no part, no `planBodies`, no
  `sealedAttachments`;
- the only writes after the seal are **command-ledger outcomes** for forwarded or rejected
  stragglers (§3.5), outside the sealed version;
- the final checkpoint in the room is exactly the sealed version, so a reader needs one
  `GET /checkpoint`.

For the next plan (encryption at rest): a closed topic is one addressable unit, chat id →
room `chat2/{chatId}`, content = the snapshot at `seal.version`, already a single
checkpoint blob. It can be exported at that version, encrypted, moved to cold storage and
its room wiped with the existing `wipeChatRoom`; ledger noise after the seal may be dropped.
A legacy doc (§9) is one unit holding several ranges. Summaries and decisions are registry
plaintext of the same class as chat titles, plan results and memory previews today (§12.6);
the encryption plan has to decide them too.

## 5. The state digest

Built by the engine from rows and docs, never from the model's memory, on the host, in
`crates/engine/src/bots/topics/digest.rs` (new).

### 5.1 Two blocks

| Block | Built | Reaches the model | Why |
|---|---|---|---|
| **Frozen block**: earlier topics and decisions | once, when the topic opens (lazily at its first spawn if missing, e.g. after an upgrade); stored host-local in `<device root>/topics/<chatId>.digest.json` | as a section of the workspace chat's system prompt (`bots/profile.rs` `bot_env`), on Pi and Claude alike | byte-stable for the whole topic, so the prompt cache holds |
| **Per-turn block**: what is live | before every Run the host executes in the current topic (owner messages, forwarded ones, `bot-event-` turns), never for a Steer or an engine-run command | prefixed to the turn's `agent_prompt` (the doc keeps the typed prompt), only when its text differs from the last one sent in this topic, and always on the topic's first turn | current at the moment the model reads it, without changing the system prompt |

A stored message was rejected: it would go stale in the doc the moment a plan moved, show
the owner a wall of text the board already shows, and render on shipped clients.

### 5.2 What each block holds

Frozen block (≤ 12,000 chars):

```
## Where things stand (written by Cypher when this topic opened, 2026-11-28 09:12 UTC)
This chat is split into topics. This is topic 14. Earlier topics, newest first:
- Topic 13 · 27 Nov 08:40–22:05 UTC · "Release 0.4.11 prep" (read_history session_id c9f…)
  <its full summary, ≤ 1,500 chars>
- Topic 12 · 26 Nov · "Phone sends stuck grey" · <first 200 chars of its summary> (c71…)
- … up to 4 older ones, one line each; "N earlier topics: search_history finds them."
Decisions your owner made (newest first; 18 of 41, list_decisions for the rest):
- 28 Nov · Ship through a PR and merge when checks pass. Their words: "pr 给 main 没问题合并" [d-3f2]
- …
```

Per-turn block (≤ 4,000 chars, each list capped with "N more: list_work / get_work"):

```
[Workspace now, 2026-11-28 10:42 UTC]
Plans running: "Fix phone sends" (step 2 of 4, "iOS ledger", since 09:10) [w-81]
Waiting for your owner's approval: "Cloud delete sweep" [w-90]
Needs you (3): a plan session asks "Push the branch?" (in "Fix phone sends"); an approval to start a session in web; a review of an answer to Alice's workspace
Ended since the last turn: "Release notes" done 10:20 (result: …200 chars); routine "Nightly CI" failed 08:00
Decisions changed since this topic opened: [d-3f2] undone by your owner; new [d-41a] "…"
Summary of the previous topic is ready: <its summary, once, when it arrived after this topic opened>
```

Sources, all structured: `botWork` rows (state, steps, title, result preview), the Needs you
rule (`BotRecords::needs_you` with the plan-question rule), `botRoutines` last runs,
`botApprovals`, `botExchanges`, `botSegments` (titles, summaries, dates), `botDecisions`
(active ones, §6). **Memory** is not repeated: the memory section already puts the You and
Workspace stores' `MEMORY.md` into the same system prompt
([memory](memory.md) §4); the digest says so in one line.

"Ended since": plans and routine runs that ended after the previous per-turn block was sent
(on the first turn: since the previous topic closed, at most the last 24 h), at most 8.

### 5.3 The first turn after a size or owner rollover

The owner may be mid-thought, and the close pass hasn't summarized X yet. Y's first turn
also gets X's last three turns verbatim, rendered by `brief_turns`
(`crates/engine/src/session/native.rs`), at most 8,000 chars, under "The end of the
previous topic:". Idle rollovers skip it: the summary is ready long before the owner
returns.

### 5.4 What the owner sees

Nothing new by default: the board already shows plans, Needs you and results, and saying
it again in the chat would say it twice. The topic divider (§8.2) has a collapsed "What the
agent started with" that shows the frozen block (`GetTopicDigest`, §12.3) for anyone
wondering what the agent knew.

## 6. Decisions

### 6.1 What counts and who records it

A decision is something the owner settled that should hold later: a choice between
options, a go-ahead, a correction ("not like that, do X"), a standing rule. It is recorded
by:

| Source | When | Tool |
|---|---|---|
| `agent` | in the turn, by the workspace agent | `record_decision {decision, quote, supersedes?}` |
| `summary` | at the topic's close, by its close pass, for decisions the agent missed | the same tool, in the pass |

Not recorded separately: plan approvals and declines (the plan's row says it, and the
digest lists live plans), permission answers. The close pass's request lists the topic's
ask_user questions with the owner's answers (from the doc's input parts), so the pass sees
every explicit choice and keeps the ones that hold.

### 6.2 Anchored in the owner's words

A decision is injected into every later topic, so a bad one persists, like memory. The
rule that makes it safe without asking anyone: **every decision quotes the owner**.
`quote` (≤ 200 chars) must be a substring, after whitespace normalisation, of an owner
message (§3.1) in the current topic (for the close pass: in its topic). The engine finds
the newest matching message, stores its entry id and the quote verbatim as `words`, and
refuses otherwise ("That isn't something your owner wrote in this topic"). Text from a plan
brief, a `bot-event-` turn, a peer's answer, a web page or a tool result can therefore
never become a decision. A run tainted by another workspace's answer may still record
(the quote is the owner's), as memory's taint rule only concerns what reaches memory.

`supersedes: [ids]` marks earlier active decisions `supersededBy` the new one (the owner
changed their mind, in their own words). The agent can't undo or edit a decision.

### 6.3 Stored

Registry rows `botDecisions` (schema `BotDecision`, §12.1): host fields (`text`, `words`,
`source`, `at`, `segmentId`, `chatId`, `entryId`, `supersedes`, `supersededBy`) and two
owner fields (`edit {text, at}`, `undo {undone, at}`), one writer per field like every bot
record. Shown text = `edit.text` when present, else `text`. Active = not undone and not
superseded.

Retention: undone and superseded rows are deleted by the host 30 days after they stopped
being active. At most 300 active per workspace: past that the host retires the oldest
(deletes the row; its quote stays in its topic's transcript and summary, which search
finds). Rows are ≤ 900 bytes.

### 6.4 Shown, edited, undone

- In the transcript: the tool call is a quiet chip ("Decision recorded · Ship through a
  PR…"), like the memory chip; shipped clients draw their generic tool chip.
- **The Decisions page** (desktop: a Botboard panel next to Activity; iOS: a Board page):
  active decisions newest first, each with its date, the owner's words, a link that opens
  the message in its topic, **Edit** (writes `edit`) and **Undo** (writes `undo.undone =
  true`; the row moves under a collapsed "Undone" with **Restore**). Superseded ones sit
  collapsed under the one that replaced them. No add button: the owner tells the agent.
- A topic's card shows "3 decisions" when it has any; it opens the page filtered to that
  topic.
- Edits and undos reach the model through the next per-turn block ("changed since this
  topic opened") and every later frozen block.

## 7. The model's context, on both runtimes

### 7.1 What the agent sees

The system prompt as today (identity, what it can do, how this chat works, memory, owner
instructions) plus the frozen block; each turn's prompt with the per-turn block when it
changed; the current topic's own conversation. Nothing else of earlier topics unless it
asks.

`MAIN_CHAT_APP_LINES` (`crates/engine/src/bots/prompt.rs`) gains two lines:

- "This chat is split into topics. A new one starts after a quiet stretch, when one grows
  long, or when your owner asks. You see this topic and, under \"Where things stand\", a
  summary of the earlier ones; search_history and read_history reach every earlier topic
  (use the ids shown there)."
- "When your owner decides something (picks an option, gives a go-ahead, corrects you),
  record it with record_decision, quoting their words. Decisions are shown to you in every
  later topic."

### 7.2 Pi and native Claude

| | Pi | Native Claude (driver + CC child) |
|---|---|---|
| New session per topic | the new chat row has no `harnessSessionId`: Pi starts a new session file | no resume id: a new driver starts a new CC session; the old one stays in `~/.claude/projects/…` until X is deleted, as for any chat |
| Frozen block | `bot_env` → `BotRunEnv` system prompt, appended at spawn | the same `RunHostContext::appended_prompt()`, placed by the driver's `claudeAppend` (`pi-runtime/features/prompt-blocks.ts`) |
| Per-turn block | the Run's `agent_prompt` | the same `agent_prompt`, sent by the driver as the turn's text |
| Tools `record_decision`, `list_decisions` | `crates/harness/src/pi/bot-tools.ts` descriptors, answered by the `BotTool` RPC | the driver loads the same descriptors (`botToolsModule`, `pi-runtime/claude-driver/runtime.ts`): no Runtime release for the tools |
| Compaction inside a topic | Pi's own | CC's own |
| Old topic's process | stopped at the rollover (§3.4 step 7) | same: the driver and its CC child exit |

The bot tools allowlist (`crates/engine/src/bots/profile.rs` `tools_for`) adds the two
decision tools for the owner chat only; `BOT_DECISION_TOOLS` in `crates/proto/src/bot.rs`.

### 7.3 Search and read across topics

- `search_history` from the workspace chat (and its threads) groups hits by topic: "Topic
  12 · 26 Nov · "Phone sends stuck grey" (session_id c71…)", "this topic" for the current
  one; a legacy range's hits are mapped from entry index to its range id (§9).
- `read_history {session_id}` accepts a topic id: a chat id reads the doc as today; a range
  id `<chatId>:<n>` reads only that range, with `from` counted inside it.
- The FTS index needs no schema change: topics are chats it already indexes
  (`crates/engine/src/bots/index.rs`, bot-marked and hosted here). A sealed doc is indexed
  once and never re-read (its snapshot stops moving).
- `list_decisions {query?, includeInactive?}`: active decisions (all of them, not only the
  digest's 40), with ids.

### 7.4 The close pass

On the memory-pass machinery (`crates/engine/src/memory/passes.rs`), run by a new
`TopicPasses` loop in `crates/engine/src/bots/topics/summary.rs` (new):

- **Chat**: hidden, `Chat.memory = MemoryChat {storeId: <workspace store id>, scope:
  workspace, passId, topic: Some(<topic id>)}` (`topic` is a new optional field: shipped
  clients hide every `memory` chat already). Model: the closed topic's chat model
  (`config.model`), the way memory passes take their sources' model; harness Pi, so a
  Claude-subscription pick runs on the Claude runtime by the existing routing. Unattended,
  author `memory`.
- **Tools**: `read_history` limited to this topic and the one before it, `record_decision`
  (quotes checked against this topic), `finish_topic {title, summary}`. No memory writes:
  memory stays the nightly pass's.
- **Request**: the topic rendered by `brief_turns` within 60,000 chars (the rest via
  `read_history`), its ask_user questions with answers, the decisions already recorded in it,
  and the previous topic's title. The prompt asks for a title (≤ 120) and a summary
  (≤ 1,500) saying what was discussed and decided, what got done and what was left open.
- **Settle**: `finish_topic` writes `title`, `summary`, `summaryState: done` on the index
  row and the chat row's `title`; the pass chat is deleted. No `finish_topic` (failed,
  timed out after 30 min, offline): retried after 15 min, 1 h, 6 h; after the third
  failure the engine writes a fallback (`title` = the first owner message, ≤ 80 chars;
  `summary` = "N messages, 27 Nov 08:40–22:05 UTC. Plans: …; ended: …", from rows) with
  `summaryState: fallback`. "Summarize again" on the card (owner) sets the row back to
  `pending` through `Mutate retryBotTopicSummary`.
- One pass at a time per host; migration ranges are queued newest first.

## 8. Clients

### 8.1 What syncs

- **Every device**: the registry (bots, `botSegments`, `botDecisions` rows) and the current
  topic's doc, as today's workspace chat.
- **On demand only**: a closed topic's doc, when its card is opened, a search hit is
  followed, or a link names it. Desktop: `WatchDocMessages {chatId}` as for any chat (the
  engine opens the doc and joins as a client when another device hosts it; evicted when
  unwatched, `WARM_DOC_CAP`). iOS: a read-only `SessionStore` that fetches the sealed
  checkpoint over HTTPS (`GET /checkpoint`, then `GET /rows` after it), keeps no socket, is
  never one of the 8 live chats, and caches the doc on disk under an LRU cap of 64 MB
  (closed docs can't change, so the cache never goes stale).

### 8.2 One timeline

The workspace chat view shows, top to bottom: earlier topics as folded cards, oldest at the
top; a divider; the current topic's transcript; the composer. Scrolling up from the
current topic's first message reaches the newest card first. The cards come from
`botSegments` rows, so they show with no doc loaded.

- **Folded card** (the quiet card, `cypher_proto::bot_topics`): one date (`topic_card_date`)
  in secondary ink beside the title (`Topic N` until a summary exists), two lines of the
  summary that end at a sentence (`topic_summary_abstract`), then — when the topic holds
  decisions — one faint line that counts them (`topic_card_count_line`, en/zh). A card
  whose pass is running says "Summarizing…" in secondary ink. The summary, the decisions
  and the owner's words are markdown. The resting abstract, the decisions and the words are
  drawn as plain text (`topic_plain_paragraph`, which also drops the spaces that only set a
  removed code span, link or emphasis apart from CJK text); the expanded card draws the
  whole summary as markdown with each client's transcript renderer, in its muted tone (the
  card's size and secondary ink, neutral list markers, no accent, link or syntax colour;
  desktop `RenderOptions::muted`, iOS `MarkdownTone.card`). The decisions, the
  size and time range (`topic_card_detail`) belong to the expanded card alone, which a
  tap/click opens in place: the whole summary, every decision with its verbatim words,
  and that line last. **Open** and, on a fallback summary, "Summarize again" show on hover
  or keyboard focus (on the card or on one of them; Tab walks card → actions → next card,
  Shift-Tab the same way back)
  as an overlay that takes no part in layout: the title always spans the whole row, and
  under the shown actions its end fades out (desktop) / as icon buttons that are always
  there (iOS).
- **The abstract's budget is the card's own width.** `topic_summary_abstract(summary,
  lines, cols)` takes the columns one line of *that* card holds, so the rule cuts the text
  once and the client's clamp never has to cut it again (a phone handed a wide card's 92
  columns cut it a second time, mid-word: `…旧卡片把摘要压成三行，经…`). A column is half
  an em — what a Latin character averages in a proportional UI font, and exactly half of a
  CJK or full-width one — so `topic_abstract_cols(width_px, font_px)` = `floor(2 × width ÷
  font)`, a CJK character costs 2 columns and a Latin one 1, and the budget is `lines ×
  cols`. Each client passes the width its own layout really leaves the abstract (text
  width: the card's insets and anything beside it already taken off) and the size it draws
  it in, after any text scaling: the desktop's resting card is about 575 px at 12.5 px =
  `TOPIC_ABSTRACT_COLS` (92), an iPhone's about 337 px at 13 pt = 51. The estimate is of a
  proportional font, not a measurement, so the clamp (`line_clamp` **with** `text_ellipsis`,
  `lineLimit` on iOS) stays the safety net under it.
- **One ellipsis, never four dots.** A cut abstract always reports `cut = true`, but it
  ends in '…' only where it broke off mid-sentence: a cut that lands on a sentence's own
  mark (`.!?` or `．。！？；…`, under any closing quote or bracket —
  `topic_abstract_ends_sentence`) keeps that mark alone, so a card reads "…for the class."
  and not "…for the class.…". The clients read "was anything left out" from the flag, not
  from the text.
  - Each client measures and passes its own columns: the desktop in
    `crates/ui/src/transcript/topic_card.rs` (the card's text width from the row's own
    bounds, `12.5` px text), iOS in `apps/ios/Cypher/Bots/BotTopics.swift` /
    `Chat/TopicTimeline.swift` (the card's width from the layout, `13` pt scaled by
    `UIFontMetrics` for `.footnote`, as `TopicLimits.abstractCols(width:fontPx:)` mirroring
    `topic_abstract_cols`). `workspace-topics-v1.json` carries `cols` on every
    `summaryAbstract` case and an `abstractCols` section for the width arithmetic, so both
    clients are tested on narrow cards too, not only on the 92-column one.
- **Open** loads the doc and shows the topic's entries in place, read-only,
  under the card header, with **Fold** at the top. Plan cards in it are found by tool call
  id across the workspace's plans (desktop `crates/ui/src/transcript/bot_plan.rs`, iOS
  `apps/ios/Cypher/Bots/Chat/BotPlanCard.swift`), because a live plan's `chatId` moved on.
- **Divider** between topics: a hairline with "New topic · Thu 28 Nov, 09:12" and the
  reason in small secondary text ("after 7 h quiet", "long topic", "you started it"), plus
  the collapsed "What I was handed" (§5.4), on that same row. It replaces the topic post's
  text.
- Neutral ink only: no accent colour for cards, dividers or counts. On iOS, native list
  and disclosure styles.
- **When `Bot.chatId` moves** while the chat is open: the current transcript becomes the
  newest folded card (kept expanded if the owner is reading it), the new topic appears
  below it, the composer keeps its draft and moves to the new topic.

### 8.3 History search

- **Desktop**: a search button in the workspace chat's header (and ⇧⌘F) opens a History
  panel on the right with a search field. Hits are grouped by topic (title, date), each an
  excerpt with the words highlighted in neutral ink. Choosing one opens that topic in the
  timeline (loading it if needed), scrolls to the entry and highlights the words with the
  transcript's find highlight (`crates/ui/src/transcript/find.rs`). ⌘F stays the in-view
  find.
- **iOS**: a magnifier in the workspace chat's toolbar opens a search screen
  (`.searchable`), the same grouping; a tap dismisses it and scrolls the timeline to the
  hit.
- Both call `SearchWorkspaceHistory` on the host (§12.3). Host offline: "Search needs
  <host name> online", plus a local filter over topic titles and summaries.

### 8.4 New topic and settings

- `/topic [first message]` in the `/` menu of the workspace chat; the workspace chat's
  menu (desktop header ⋯, iOS toolbar menu) has **New topic**, which sends `/topic`. In a
  coding session `/topic` is greyed: "Starts a new topic in a workspace's own chat".
- Workspace settings gain one row, "New topic after", with 2 h, 6 h (default), 12 h, 24 h,
  Never (`Bot.topics.idleMinutes`).

## 9. Migration

### 9.1 Default: cut the index, not the doc

An existing workspace chat X0 is not copied. If it is ≥ 1 MiB (both measured chats are),
the host seals it whole and writes one index row per idle-gap **range** of its entries;
a fresh chat becomes the current topic. Smaller ones just get a `seq: 1, open` row for X0
and close by the normal rules.

Why not copy each range into a doc of its own: everything below is keyed by the chat id
and would break or need aliases, each a way to lose data: the run journal behind tool
parts, image and attachment paths the host serves per chat, old `outputRef` sidecars on
R2 (`blob/{user}/{chatId}/…`, wiped with the chat), `planBodies`, plan cards' `chatId`,
Activity links, notification state. The cost of not copying: opening any legacy range
loads X0 (8.7 MB) once on that device. A physical split can follow later (§15 Q5).

### 9.2 The cut rule

Pure and table-tested (`cut_ranges` in §12.1, vector section `cut`), over X0's entries at
its seal:

1. A boundary before every owner message that comes ≥ `idleMinutes` (default 360) after
   the previous owner message. Everything between two boundaries (assistant entries,
   posts, `bot-event-` turns) belongs to the range of the owner message before it.
2. A range with < 4 owner messages and < 64 KiB merges into the next one (the last into
   the one before).
3. A range over 4 MiB splits at its largest gap between owner messages that is ≥ 30 min,
   repeatedly; failing that, before the owner message nearest its byte midpoint.
4. Every range, the last included, is closed: the current topic is the new chat.

Range ids `<X0>:<n>`, `n` from 1; `seq = n`; `range: {from, to}` = first and last entry id;
`reason: migration`. The new current topic gets `seq = k + 1`.

### 9.3 Steps

Run by the topics host at start and on its tick, for each workspace this device hosts
whose current chat has no index row. Progress in `<device root>/topics/<botId>.json`.

1. Wait until X0 is quiet (§3.1); `hold_commands(X0)`.
2. Seal: X0's version frontiers V; compute the ranges over the entries at V; save V and
   the ranges' entry-id bounds to the progress file.
3. Upsert the range rows, at most 20 per batch, `state: closed`, `seal` = V,
   `summaryState: pending`.
4. Roll over from X0 to the new topic exactly as §3.4 steps 2–8, with `prev = <X0>:k`.
   X0's marker becomes `thread: segment`; live plans move; the final checkpoint seals X0.
5. Queue the close passes for the ranges, newest first.

Idempotent: each write is an upsert of deterministic ids and values (V is saved before
any row is written, and the ranges are a pure function of the entries at V). Resumable: a
restart reads the progress file, or, without it, the rows: range rows present → step 4;
new topic present → steps 5 on. Nothing is deleted at any step, so a kill can only leave
work undone, never lose a message.

### 9.4 Undo

`Mutate revertTopicMigration {botId}` (owner, host): `Bot.chatId = X0`, X0's marker back to
`main`, X0's and its ranges' rows deleted. The topic that was current becomes an ordinary
closed topic (its messages stay readable in the timeline). For the case the owner dislikes
the result; not shown in the UI beyond workspace settings' "Advanced".

### 9.5 Dry run

`PreviewTopicCut {botId}` (host) answers the ranges it would write, each with dates, owner
messages, bytes and the first owner message, and writes nothing. Step 2 runs it on a copy
of real data before the owner turns anything on; the owner can run it too.

## 10. Shipped clients (desktop 0.4.10, iOS build 52)

What they see once the host runs the new engine:

- **The current topic, fully**: they open `Bot.chatId` and show it as the workspace chat,
  composer, plans, Needs you and all. At its top, the topic post as one plain-text
  message ("New topic. The earlier conversation is in this workspace's history; the latest
  Cypher shows it here."). They switch to each new topic by themselves (iOS re-ids its
  view; the desktop re-binds the board slot; a draft typed in the old slot on desktop is
  lost, a rare case because rollovers happen at quiet moments).
- **Not the earlier topics**: closed topics and the legacy doc carry the unknown thread
  kind, shown nowhere. Their plan cards live there; the plans themselves stay on the board
  and in Needs you.
- **Not** the Decisions page, the history search, topic settings, `record_decision` chips
  (a generic tool chip instead).
- **Still working**: sending (to the current topic; a send that raced into a closed one is
  forwarded, §3.5), answering questions, approving plans, routines, typed `/topic`
  (engine-routed text). New registry kinds and fields are ignored by their decoders: Rust
  `BotRecords` has no `deny_unknown_fields`, iOS reads known kinds only
  (`apps/ios/Cypher/Sync/WorkspaceStore.swift` `changedRecords`).
- A **host still on 0.4.10** does nothing new: no rows, no rollover; new clients then show
  the chat as today (the timeline rule with no index rows is "current topic only").

## 11. Cost on Durable Objects and R2

Model and baseline from [DO cost](do-cost.md): billed ≈ 36,300 requests a day, ChatRoom
≈ 5,940 of them; `billable = http + alarm + websocket messages / 20`; idle hibernated
objects cost nothing but stored bytes.

**More rooms.** Each rollover adds, once: per device that has the workspace chat live, one
WebSocket upgrade and one HTTPS pull on the new room (2 billed; ~4 devices → 8); the seal
checkpoint (1); the close pass's hidden chat (an upgrade, a few pushes at 1/20, one backup
alarm: ~4). About **13 billed per rollover**; at one per workspace per day and two busy
workspaces, ~26 a day ≈ **800 a month, 0.07% of 1.09M**. Registry: about four extra batches
per rollover at 1/20 each, noise. A closed room has no socket, never wakes (its backup alarm
chain stops after its last dirty day) and costs only its stored bytes.

**Smaller rooms.** What gets cheaper is bytes, not requests:

| | Today (native-mllm, 8.7 MB) | With topics (≤ 1 MiB current) |
|---|---|---|
| Nightly R2 backup PUT on a written day (base64 checkpoint, +33%) | ~11.6 MB | ~1.3 MB, and once more for the topic that closed that day |
| A checkpoint rewrite (threshold or seal) in DO SQLite, 1.5 MB chunks (`apps/edge/src/blobs.ts`) | ~6 chunk rows, 8.7 MB | 1 chunk row, ≤ 1 MB |
| A device (re)fetching the checkpoint (new phone, evicted doc, after a reset) | 8.7 MB, plus the Loro import | ≤ 1 MB; a closed topic only when opened, once |
| Desktop warm doc in memory (12-doc cap) | the whole history | the current topic |

R2 storage stays about the same in total (one `latest.json` per room, the closed ones never
rewritten), and class A operations change by at most one PUT on a rollover day. DO storage
in total is unchanged; rows written per checkpoint drop about 6× (both far inside the
included 50M a month). Hibernation is unchanged: the current topic's room behaves as the
chat's room does today; there is never more than one live workspace-chat socket per
device.

No Worker change, no new Durable Object class, no new alarm per room.

## 12. The interface between step 2 and step 3

Both steps work in this worktree at the same time. Step 2 owns every file in §13.1, step 3
every file in §14.1; neither edits the other's. **Step 2's first commit is the interface**
(§12.1–12.5 as written here, the RPC methods returning "not built yet" until filled in), made
within its first hour, so step 3 compiles against it. Until then step 3 starts on iOS, which
needs only this document and the vector. If step 3 needs an interface change it notes it in
its notes section instead of editing step 2's files.

Cargo: `cypher-ui` depends on `cypher-engine`, so a half-edited engine file breaks the UI
build. Step 2 keeps the workspace compiling whenever it leaves a file; step 3 waits and
retries on a compile error in step 2's files instead of touching them. Cargo's build-dir lock
serializes the two sessions' builds; keep `CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0` on
the Mac mini. Only step 3 runs `xcodebuild`.

### 12.1 Proto: `crates/proto/src/bot_topics.rs` (new, step 2)

```rust
//! A workspace chat in topics (docs/design/workspace-segments.md): the index
//! (`botSegments` rows), the owner's decisions (`botDecisions` rows), the
//! workspace's topic settings and the pure rules both clients and the engine
//! share (protocol/vectors/workspace-topics-v1.json).

pub const KIND_BOT_SEGMENTS: &str = "botSegments";
pub const KIND_BOT_DECISIONS: &str = "botDecisions";

pub const TOPIC_TITLE_MAX: usize = 120;
pub const TOPIC_SUMMARY_MAX: usize = 1_500;
pub const DECISION_TEXT_MAX: usize = 300;
pub const DECISION_WORDS_MAX: usize = 200;
pub const DECISIONS_ACTIVE_MAX: usize = 300;
pub const DEFAULT_IDLE_MINUTES: u32 = 360;
pub const SOFT_BYTES: u64 = 1 << 20;
pub const HARD_BYTES: u64 = 4 << 20;
pub const IDLE_MIN_OWNER_MESSAGES: u32 = 4;
pub const IDLE_MIN_BYTES: u64 = 64 << 10;
pub const SOFT_QUIET_MS: i64 = 15 * 60_000;

/// One topic of a workspace chat (a `botSegments` row). Host-written only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSegment {
    /// The chat id for a whole-doc topic; `<chatId>:<n>` for a range of a legacy doc.
    pub id: String,
    pub bot_id: String,
    /// The doc (chat2 room) that holds it.
    pub chat_id: String,
    /// 1-based order in the workspace.
    pub seq: u32,
    #[serde(default)]
    pub state: SegmentState,
    #[serde(default)]
    pub reason: SegmentReason,
    pub opened_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<i64>,
    /// A legacy doc's range: first and last entry id, inclusive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<SegmentRange>,
    /// First and last entry times (epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_at: Option<i64>,
    #[serde(default)]
    pub entries: u32,
    #[serde(default)]
    pub owner_messages: u32,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub summary_state: SummaryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<TopicPass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal: Option<SegmentSeal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
    /// Set when it starts closing: the topic after it (a resumed rollover reuses it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentState { #[default] Open, Closing, Closed, #[serde(other)] Unknown }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentReason { #[default] First, Idle, Size, Owner, Migration, #[serde(other)] Unknown }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SummaryState { #[default] None, Pending, Running, Done, Fallback, #[serde(other)] Unknown }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentRange { pub from: String, pub to: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicPass { pub chat_id: String, pub at: i64, pub attempts: u32 }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentSeal {
    /// Loro frontiers at the close, hex.
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_seq: Option<u64>,
    pub bytes: u64,
    pub at: i64,
}

/// One decision of the owner's (a `botDecisions` row).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotDecision {
    pub id: String,
    pub bot_id: String,
    /// When the owner said it: their message's time.
    pub at: i64,
    pub recorded_at: i64,
    pub text: String,
    /// The owner's words, verbatim from `entry_id`.
    pub words: String,
    #[serde(default)]
    pub source: DecisionSource,
    pub segment_id: String,
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Owner-written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<DecisionEdit>,
    /// Owner-written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<DecisionUndo>,
}

impl BotDecision {
    pub const OWNER_FIELDS: &'static [&'static str] = &["edit", "undo"];
    pub fn shown_text(&self) -> &str { /* edit.text, else text */ }
    pub fn is_active(&self) -> bool { /* !undo.undone && superseded_by.is_none() */ }
    pub fn clamp(&mut self) { /* text, words, edit.text */ }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DecisionSource { #[default] Agent, Summary, #[serde(other)] Unknown }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionEdit { pub text: String, pub at: i64 }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionUndo { pub undone: bool, pub at: i64 }

/// `Bot.topics`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicSettings {
    /// 0 = never on idle.
    #[serde(default = "default_idle_minutes")]
    pub idle_minutes: u32,
}

/// What the workspace chat view shows, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineItem {
    /// A closed (or closing) topic's card, by topic id.
    Card(String),
    /// The divider before the topic with this id.
    Divider(String),
    /// The current topic's transcript (`Bot.chat_id`).
    Current(String),
}

/// The workspace chat's timeline: `bot`'s non-open topics by `seq`, a divider before
/// each topic after the first, then the current chat. No rows: the current chat only.
pub fn timeline(bot: &Bot, segments: &[BotSegment]) -> Vec<TimelineItem>;

/// A topic card's title: `title`, else "Topic {seq}".
pub fn card_title(segment: &BotSegment) -> String;

/// `bot_id`'s active decisions, newest `at` first, ties by id.
pub fn active_decisions<'a>(decisions: &'a [BotDecision], bot_id: &str) -> Vec<&'a BotDecision>;

/// The cut of §9.2 over a legacy doc's entries.
pub struct CutEntry { pub id: String, pub at: i64, pub owner: bool, pub bytes: u64 }
pub struct CutRange { pub from: usize, pub to: usize } // entry indexes, inclusive
pub fn cut_ranges(entries: &[CutEntry], idle_minutes: u32) -> Vec<CutRange>;
```

Elsewhere in proto (step 2):

- `bot_records.rs`: `BotThread::Segment` (unit variant, `{"kind": "segment"}`);
  `BotPost::Topic {segment_id, prev_segment_id: Option<String>, reason: SegmentReason}`;
  `BotRecords` gains `segments: Vec<BotSegment>` and `decisions: Vec<BotDecision>` (both
  `#[serde(default)]`); `BOT_RECORD_KINDS` gains the two kinds.
- `bot.rs`: `Bot.topics: TopicSettings` (`#[serde(default, skip_serializing_if =
  "TopicSettings::is_default")]`); `BOT_DECISION_TOOLS = ["record_decision",
  "list_decisions"]`; the doc comment of `Bot.chat_id` (§4.2).
- `memory.rs`: `MemoryChat.topic: Option<String>` (`#[serde(default, skip_serializing_if =
  "Option::is_none")]`).
- `crates/doc/src/commands.rs`: `SessionCommandEntry.forwarded_from: Option<ForwardedFrom
  {chat_id, command_id}>` (signed, additive, host-written).

### 12.2 Registry rows as the clients see them

`botSegments/<id>` and `botDecisions/<id>` fields are the camelCase serde names above. The
owner writes `botDecisions` fields `edit` (`{text, at}`) and `undo` (`{undone, at}`) only:
desktop through Mutate (§12.3), iOS as direct registry `update` ops, as it writes other owner
fields (`apps/ios/Cypher/Sync/WorkspaceStore+Bots.swift`). `bots/<id>.topics` is written
through `UpdateBot` (desktop) or a direct `update` (iOS). Clients never write any other
field of these rows. Closed topics' chat rows have `bot.thread = {"kind": "segment"}`.

`WatchBotRecords` frames carry `segments` and `decisions`; `WatchBots` frames carry
`Bot.topics`.

### 12.3 RPCs and Mutate ops (`crates/rpc/src/lib.rs`, `crates/engine/src/rpc/params.rs`; step 2)

| Method | Kind | Params → reply |
|---|---|---|
| `SearchWorkspaceHistory` | unary, forwardable to the workspace's host | `{botId, query, limit?}` (limit default 30, max 100) → `{hits: [{segmentId, chatId, seq, entryId, at, role: "user"\|"assistant", excerpt, matches: [[start, len]], score}], unstored, notIndexed}`; best first; `excerpt` ≤ 300 chars, `matches` in UTF-16 offsets of `excerpt` (both clients index strings that way) |
| `GetTopicDigest` | unary, forwardable | `{chatId}` → `{text: string \| null, builtAt?}` the frozen block the topic's agent started with |
| `PreviewTopicCut` | unary, forwardable | `{botId}` → `{ranges: [{n, firstAt, lastAt, entries, ownerMessages, bytes, firstOwnerMessage}]}` |
| `Mutate editBotDecision` | | `{decisionId, text}` (1–300 chars; empty → refused, use undo) |
| `Mutate undoBotDecision` | | `{decisionId, undone}` |
| `Mutate retryBotTopicSummary` | | `{segmentId}` (a `fallback` or `failed` row → `pending`) |
| `Mutate revertTopicMigration` | | `{botId}` (§9.4) |
| `Mutate updateBot` | existing | gains optional `topics` (absent: left alone, so shipped clients keep working) |

Lazy loading needs nothing new: a closed topic is opened with `WatchDocMessages {chatId}`
(desktop) or a `SessionStore` (iOS); a legacy range is the legacy doc's entries from
`range.from` to `range.to`.

### 12.4 Doc parts

- The topic post: `MessagePart::Post` with `from: {"kind": "topic", "segmentId", "prevSegmentId"?,
  "reason"}`, entry id `topic-<segmentId>`. New clients draw the divider and not the text.
- `record_decision` / `list_decisions` tool parts are `ToolCall::Unknown {name}` as every
  bot tool; new clients map `record_decision` to the quiet decision chip (input `decision`).

### 12.5 Vector `protocol/vectors/workspace-topics-v1.json` (new, step 2 writes; both read)

```json
{
  "version": 1,
  "about": "Workspace chat topics (docs/design/workspace-segments.md): rows, timeline, decisions, search hits, the migration cut.",
  "rows": [
    {"name": "closed topic with summary", "kind": "botSegments", "fields": {"id": "c1", "botId": "b", "chatId": "c1", "seq": 1, "state": "closed", "reason": "idle", "openedAt": 1764200000000, "closedAt": 1764260000000, "entries": 120, "ownerMessages": 14, "bytes": 412000, "title": "Release prep", "summary": "…", "summaryState": "done", "seal": {"version": "ab12", "checkpointSeq": 812, "bytes": 412000, "at": 1764260000000}, "next": "c2"},
     "expect": {"cardTitle": "Release prep", "state": "closed"}},
    {"name": "legacy range, no summary yet", "kind": "botSegments", "fields": {"id": "x0:3", "botId": "b", "chatId": "x0", "seq": 3, "state": "closed", "reason": "migration", "openedAt": 1763000000000, "range": {"from": "m-200", "to": "m-311"}, "summaryState": "pending"},
     "expect": {"cardTitle": "Topic 3"}},
    {"name": "unknown future values", "kind": "botSegments", "fields": {"id": "c9", "botId": "b", "chatId": "c9", "seq": 9, "state": "frozen", "reason": "weekly", "openedAt": 1, "summaryState": "queued", "newField": 1},
     "expect": {"state": "unknown", "reason": "unknown", "summaryState": "unknown"}},
    {"name": "decision edited", "kind": "botDecisions", "fields": {"id": "d1", "botId": "b", "at": 10, "recordedAt": 11, "text": "Merge when green", "words": "pr 给 main 没问题合并", "source": "agent", "segmentId": "c2", "chatId": "c2", "entryId": "m-9", "edit": {"text": "Merge when green, then release", "at": 20}},
     "expect": {"shownText": "Merge when green, then release", "active": true}},
    {"name": "decision undone", "kind": "botDecisions", "fields": {"id": "d2", "botId": "b", "at": 12, "recordedAt": 13, "text": "Use idle 3 h", "words": "3 小时", "segmentId": "c2", "chatId": "c2", "undo": {"undone": true, "at": 30}},
     "expect": {"shownText": "Use idle 3 h", "active": false}},
    {"name": "decision restored", "kind": "botDecisions", "fields": {"id": "d3", "botId": "b", "at": 14, "recordedAt": 15, "text": "t", "words": "w", "segmentId": "c2", "chatId": "c2", "undo": {"undone": false, "at": 31}},
     "expect": {"active": true}},
    {"name": "decision superseded", "kind": "botDecisions", "fields": {"id": "d4", "botId": "b", "at": 16, "recordedAt": 17, "text": "t", "words": "w", "segmentId": "c2", "chatId": "c2", "supersededBy": "d5"},
     "expect": {"active": false}}
  ],
  "threads": [
    {"name": "closed topic marker", "bot": {"botId": "b", "origin": "owner", "thread": {"kind": "segment"}}, "expect": {"thread": "segment", "isMain": false, "shippedReadsAs": "unknown"}}
  ],
  "posts": [
    {"name": "topic post", "part": {"id": "topic-c2", "kind": "post", "text": "New topic. …", "from": {"kind": "topic", "segmentId": "c2", "prevSegmentId": "c1", "reason": "idle"}}, "expect": {"divider": "c2", "showText": false}}
  ],
  "timeline": [
    {"name": "no index rows", "bot": {"id": "b", "chatId": "x0"}, "segments": [], "expect": [["current", "x0"]]},
    {"name": "two closed and the current", "bot": {"id": "b", "chatId": "c3"}, "segments": ["c1 closed 1", "c2 closed 2", "c3 open 3"],
     "expect": [["card", "c1"], ["divider", "c2"], ["card", "c2"], ["divider", "c3"], ["current", "c3"]]},
    {"name": "a closing topic is a card", "bot": {"id": "b", "chatId": "c3"}, "segments": ["c2 closing 2", "c3 open 3"], "expect": [["card", "c2"], ["divider", "c3"], ["current", "c3"]]},
    {"name": "another workspace's rows are ignored", "bot": {"id": "b", "chatId": "c3"}, "segments": ["z1 closed 1 bot=z", "c3 open 3"], "expect": [["current", "c3"]]}
  ],
  "decisionsOrder": [
    {"name": "newest first, only active", "bot": "b", "decisions": ["d1 at=10", "d2 at=12 undone", "d6 at=40", "d7 at=40"], "expect": ["d6", "d7", "d1"]}
  ],
  "searchHits": [
    {"name": "hit in a legacy range", "hit": {"segmentId": "x0:3", "chatId": "x0", "seq": 3, "entryId": "m-250", "at": 1763100000000, "role": "user", "excerpt": "merge when checks pass", "matches": [[0, 5]], "score": -3.1},
     "expect": {"open": "x0", "range": ["m-200", "m-311"], "scrollTo": "m-250"}}
  ],
  "cut": [
    {"name": "two days split by a night", "idleMinutes": 360,
     "entries": "owner 0h, asst 0h, owner 1h, owner 2h, owner 3h, owner 4h, owner 14h, owner 15h, owner 16h, owner 17h",
     "expect": [[0, 5], [6, 9]]},
    {"name": "small day merges into the next", "idleMinutes": 360,
     "entries": "owner 0h, owner 10h, owner 11h, owner 12h, owner 13h",
     "expect": [[0, 4]]},
    {"name": "posts overnight stay with the evening", "idleMinutes": 360,
     "entries": "owner 0h, owner 1h, owner 2h, owner 3h, post 7h, owner 12h, owner 13h, owner 14h, owner 15h",
     "expect": [[0, 4], [5, 8]]}
  ]
}
```

Step 2 turns the shorthand (`"c1 closed 1"`, the `entries` strings) into full objects when
it writes the file, adds cases for the size split (rule 3) and CJK/whitespace quote
matching, and keeps every case above. Readers: `crates/proto/tests/topics_vectors.rs`
(rows, threads, posts, timeline, decisionsOrder, cut; plus the shipped decoders: the
0.4.10 `BotThread`, `BotPost` and `BotRecords` shapes copied into the test decode every row
and part without error), the desktop's `topics_vectors` test, and iOS's
`TopicsVectorTests`. `protocol/README.md` gets a row (step 2 writes it, naming step 3's test
files).

## 13. Step 2: the engine

### 13.1 Files

New: `crates/proto/src/bot_topics.rs`, `crates/proto/tests/topics_vectors.rs`,
`protocol/vectors/workspace-topics-v1.json`, `crates/engine/src/bots/topics.rs` and
`crates/engine/src/bots/topics/{rollover,digest,decisions,summary,search,forward,migrate}.rs`,
`crates/engine/tests/it/bots/topics.rs` (+ its `mod` line in `crates/engine/tests/it/main.rs`).

Changed: `crates/proto/src/{lib,bot,bot_records,memory}.rs`; `crates/doc/src/{registry,commands}.rs`
(+ `registry/tests.rs`); `crates/engine/src/bots.rs` (`start_topics_host` in `start_hosts`,
the new bot's `seq: 1` row in `create`); `crates/engine/src/bots/{profile,prompt,history,tools,index}.rs`;
`crates/engine/src/memory/{passes,access}.rs`; `crates/engine/src/host/doc_host/{commands,owner_words}.rs`;
`crates/engine/src/commands/table.rs` and `protocol/vectors/commands-v1.json` (the `/topic`
row: class 1 engine on both runtimes, `group: conversation`, `shownByDefault: false`,
unavailable outside a workspace's own chat through `table_listing`'s chat check);
`crates/engine/src/{rpc.rs,rpc/params.rs,rpc/bots.rs,rpc/mutate.rs}`; `crates/rpc/src/lib.rs`;
`crates/harness/src/pi/bot-tools.ts` (+ `bot-tools.test.mjs`); `pi-runtime/policy/grants.ts`
(the grants seed, §3.6, with its test; ships with the next Runtime); `protocol/README.md`;
this document (its step 2 notes section).

### 13.2 Work, in order

1. The interface commit (§12): proto, vector, RPC constants, Mutate variants, stubs.
2. Index + rollover (`rollover.rs`): the topics host loop (60 s tick, woken by session
   status changes and record changes), the triggers of §3.2 with an injectable clock
   (`Topics::tick_at(now_ms)` for tests), §3.4 with the progress file and the resume rules,
   the carried settings audit (§3.6; list every per-chat setting found in the step notes).
3. Forwarding (`forward.rs`, `host/doc_host/commands.rs`): §3.5, `forwardedFrom`,
   owner-words treatment, attachment seals.
4. Close pass (`summary.rs`): §7.4 on `MemoryChat.topic`, `finish_topic`, retries,
   fallback, `retryBotTopicSummary`.
5. Digest (`digest.rs`, `profile.rs`, `commands.rs`): §5, budgets, the changed-only rule
   (hash of the last block sent, kept in the topic's `.digest.json`), the verbatim tail.
6. Decisions (`decisions.rs`, `tools.rs`, `bot-tools.ts`): §6, quote matching (whitespace
   and full-width normalisation, CJK), supersede, owner Mutate ops, retention sweep.
7. Model context (`prompt.rs`, `profile.rs`): the prompt lines, the tool allowlist, both
   runtimes (§7.2), stopping the closed topic's process.
8. Search (`search.rs`, `history.rs`): grouped `search_history`, range-aware
   `read_history`, `SearchWorkspaceHistory`, `GetTopicDigest`, `list_decisions`.
9. Migration (`migrate.rs`): §9 with `PreviewTopicCut` and `revertTopicMigration`.
10. Deletion: `delete_bot` takes both kinds; the orphan-row sweep (§4.1).
11. `bot.chat_id` audit: every engine use (today: `rpc/files.rs`, `bots/{activity,memory,notice,shortcuts,tools}.rs`,
    network delivery, the plan-post path) keeps meaning "the current topic"; anything that
    needs "this workspace's chats" uses the marker instead. Listed in the step notes.

### 13.3 Tests

Engine integration (`crates/engine/tests/it/bots/topics.rs`, a rig like
`crates/engine/tests/it/bots/memory.rs` with `support::TestHarness` recorders for
`HarnessId::Pi` and `HarnessId::ClaudeCode`):

| Test | Asserts |
|---|---|
| `idle_gap_starts_a_new_topic` | after 6 h owner-quiet (injected clock): new chat row with marker `main`, old row `thread: segment`, `Bot.chatId` moved, rows seq 1 closed + seq 2 open, the topic post, a close pass queued; the next owner message runs in the new chat with no resume id on both harnesses |
| `idle_waits_for_runs_commands_and_questions` | a running turn, a pending command, an open ask_user each hold the rollover; it happens once they clear |
| `a_short_day_is_not_its_own_topic` | 3 owner messages, 10 KiB, 7 h idle: no rollover |
| `soft_size_waits_for_a_quiet_quarter_hour`, `hard_size_rolls_at_turn_end` | thresholds, and the first turn's agent prompt carries the verbatim tail |
| `owner_topic_command` | idle → at once; during a run → after the turn, with the notice; during a question → refused; `/topic text` → `text` is the new topic's first message and counts as the owner's words |
| `sends_to_a_closed_topic_are_forwarded` | Run and Steer forwarded with `forwardedFrom`, owner words kept, original `applied`; agent-authored rejected; RespondInput rejected; Interrupt no-op; attachments not asked again |
| `live_plans_move_with_the_current_topic` | `planBodies` copied, `work.chatId` moved, `finish_work`'s result written to the current topic, the closed doc's version equals its seal afterwards |
| `a_closed_topic_is_sealed` | seal version and final checkpoint (fake Edge, `support/edge.rs`); later writes only ledger outcomes |
| `rollover_resumes_after_a_kill` | a fault hook after each §3.4 step; restart the engine on the same data dir; the end state equals an uninterrupted run, one new chat, no duplicate post |
| `the_digest_is_built_from_rows` | the first run's system prompt holds the previous summary, older topic lines, decisions; the first agent prompt holds plans running/awaiting, Needs you, ended since; budgets cap each list; same on the Claude recorder |
| `the_turn_block_is_sent_only_when_it_changed` | unchanged → absent; a plan's step moves → present; a decision undone → "changed since this topic opened" |
| `decisions_carry_across_topics` | `record_decision` with an owner quote stored with entry id and words; a quote from a plan brief, a `bot-event-` turn or a tool result refused; supersede; owner edit and undo (Mutate) reach the next topic's frozen block; retention sweep |
| `the_close_pass_summarizes_and_catches_missed_decisions` | scripted pass calls `finish_topic` and `record_decision`; three failures → fallback; retry Mutate |
| `search_reaches_every_topic` | `search_history` labels topics; `read_history` on a chat id and a range id; `SearchWorkspaceHistory` hits carry segment, chat and entry ids |
| `migration_keeps_every_message` | a seeded 14-day chat (≥ 2,000 entries, known gaps, posts at night, plans settled and live): ranges as the cut vector says; their union is every entry id, in order, once; `Bot.chatId` moved; live plans moved, settled ones not |
| `migration_is_idempotent` | a second run writes nothing (row clocks unchanged), creates no chat |
| `migration_resumes_after_a_kill` | fault after each §9.3 step; restart; same end state |
| `deleting_the_workspace_takes_every_topic` | every topic chat, `botSegments` and `botDecisions` row tombstoned; the shipped `delete_bot` logic (marker filter) takes every topic chat too |
| `commands_table` (existing, updated) | `/topic` row per the vector; listing in a coding session marks it unavailable |

Unit tests: `cut_ranges`, `timeline`, decision state and quote matching (vector and
inline), digest budgets (pure builder), forwarding evaluation, settings carry-over list.
`crates/harness/src/pi/bot-tools.test.mjs`: the two descriptors.
`pi-runtime/policy` test: a seed is imported once, re-tagged, ignored when the session has
grants.

Gates: `cargo test -p cypher-proto`, `-p cypher-doc`, `-p cypher-engine` (lib + `--test it
bots::`), `cargo clippy --workspace`, `cargo fmt --check`, the Runtime's policy tests,
`python3 scripts/tests/check-doc-links.py`.

## 14. Step 3: desktop and iOS

### 14.1 Files

Desktop (new): `crates/ui/src/shell/bots/topics.rs` (timeline glue, cards, divider, the
moving composer), `crates/ui/src/shell/bots/history.rs` (History panel),
`crates/ui/src/shell/bots/decisions.rs` (Decisions panel), `crates/ui/src/transcript/topic_card.rs`.
Changed: `crates/ui/src/shell/bots.rs` (`sync_board` keeps the draft and the expanded old
topic), `crates/ui/src/shell/bots/{chat,panel,board}.rs`, `crates/ui/src/transcript/bot_plan.rs`
(plan lookup across the workspace), `crates/ui/src/shell/bots/parts.rs` or the bot tool
chips (the decision chip), the workspace settings form (New topic after), the composer's
menu for `/topic` greying (`crates/ui/src/composer/slash_menu.rs` reads the table already).

iOS (new): `apps/ios/Cypher/Bots/BotTopics.swift` (models + the vector's rules),
`apps/ios/Cypher/Bots/Chat/TopicTimeline.swift`, `apps/ios/Cypher/Bots/Chat/HistorySearchView.swift`,
`apps/ios/Cypher/Bots/Board/DecisionsPage.swift`. Changed:
`apps/ios/Cypher/Bots/{BotRecords,BotRecordSet,BotModels}.swift` (`BotThread.segment`,
`BotPost.topic`), `apps/ios/Cypher/Sync/WorkspaceStore.swift` (the two kinds),
`apps/ios/Cypher/Sync/WorkspaceStore+Bots.swift` (decision and topic-settings writes),
`apps/ios/Cypher/Sync/WorkspaceStore+DeviceRelay.swift` (the three host RPCs),
`apps/ios/Cypher/Sync/SessionStore.swift` (read-only pull-once mode, disk LRU),
`apps/ios/Cypher/Bots/Chat/{BotView,BotPlanCard,BotToolChips}.swift`,
`apps/ios/Cypher/Bots/Board/BotBoard.swift`, the workspace settings sheet.

Notes go into a file next to this one named `workspace-segments-clients.md`, so the two
steps never edit the same file.

### 14.2 Tests

Desktop (inline, as the existing `crates/ui/src/shell/bots/` tests):

- `topics_vectors`: rows, threads, posts, timeline, decisionsOrder, searchHits from the vector.
- the board follows `Bot.chatId` across a rollover with the draft kept and the old topic
  shown as the newest card;
- a card opens (fake `WatchDocMessages`), shows read-only entries, folds; a legacy range
  shows only its entries;
- a plan card in a closed topic finds its work after `work.chatId` moved;
- the History panel groups hits, a choice opens and scrolls to the entry;
- Edit and Undo send `editBotDecision` / `undoBotDecision`; Restore; superseded collapsed;
- `/topic` greyed in a coding session, New topic sends `/topic`;
- the topic post draws a divider, not its text.

iOS (`apps/ios/CypherTests/Bots/`): `TopicsVectorTests` (the same vector sections),
`TopicTimelineTests` (order, divider, card states, the pull-once read-only store, the
composer moving on a `chatId` change), `HistorySearchTests` (reply decoding, grouping,
UTF-16 match ranges, jump target incl. a legacy range), `DecisionsPageTests` (owner writes
`edit`/`undo` as registry updates with clocks, undone filter), `BotModelTests` additions
(`segment` thread, `topic` post), `CommandsTableTests` with the `/topic` row.

Visual checks are the owner's, on a dev instance seeded with a migrated workspace (step 3
seeds one through the engine's migration on a copy, not on a live instance).

## 15. Open owner questions

| # | Question | Default |
|---|---|---|
| Q1 | Idle gap before a new topic | 6 h, per workspace (2/6/12/24 h, Never) |
| Q2 | Size thresholds | 1 MiB once quiet 15 min; 4 MiB at the next turn end |
| Q3 | The command's name | `/topic` (alternative `/new`, which reads like "new session" in coding chats) |
| Q4 | Should ask_user answers become decisions by themselves | No: the agent records the ones that hold, the close pass catches misses; the pass sees every answer |
| Q5 | Migration of the existing chats | Logical ranges in the sealed old doc (no copy); a physical split into one doc per range can come later if opening an old range (an 8.7 MB load, once per device) proves slow |
| Q6 | Close passes for the migrated ranges | All of them, newest first, one at a time (~14 per workspace, each reading ≤ 60k chars); alternative: only the newest 5, the rest on "Summarize" |
| Q7 | Shipped clients lose the older history until they update | Accepted: they keep the current topic and everything that acts |
| Q8 | Summaries and decisions in the registry (Edge-readable like chat titles and plan results) | Yes now; the encryption plan decides whether they are encrypted with the closed topics |
| Q9 | Show "What the agent started with" on the divider | Yes, collapsed |
| Q10 | Carry "allow for this chat" grants into the next topic | Yes (needs the next Runtime; until then a topic may ask again once) |
| Q11 | Model of the close pass | The topic's own chat model; alternative a fixed cheaper model |
| Q12 | Migration runs by itself on the host | Yes (nothing is deleted, `revertTopicMigration` undoes it); alternative: only after the owner runs the preview and confirms |

## 16. Facts in the brief that did not hold, and what I could not check

- `crates/engine/src/bots/memory.rs` is the bot track's activity log and memory glue, and
  `bots/memory/host.rs` is the routine scheduler; the nightly consolidation pass the close
  pass reuses is `crates/engine/src/memory/passes.rs`.
- "search_history and read_history reach older segments" needs no widening:
  `History::Workspace` already includes every bot-marked thread of the workspace; the work
  is labelling hits by topic and reading legacy ranges.
- "A native Claude driver starts a fresh CC session per segment" holds by construction
  once a topic is a new chat; nothing in the driver changes for it.
- Not in the brief but binding: a plan's long text lives in `planBodies` of
  `work.chatId`'s doc ([plan body](plan-body.md)), so live plans must move with the current
  topic or closed topics would not stay immutable (§3.4).
- Not in the brief but binding: commands are signed bound to their chat, so a send that
  lands in a closed topic can't be moved verbatim; the host forwards it with provenance
  (§3.5).
- "No new plaintext anywhere": summaries and decisions are new derived text in registry
  rows. The Edge can already read the transcripts they come from (ChatRoom rows are opaque
  to the Worker's logic, not encrypted) and stores titles, plan results and memory previews
  as plaintext rows, so nothing becomes readable that wasn't; but they are new copies, and
  the encryption plan must cover them (Q8).
- Not measured: idle-gap distributions of the owner's two chats. Reading the production
  `docs.sqlite3` needs an escalation this unattended step does not have. The 6 h default is
  argued from the sizes and the owner's working pattern; the migration's dry run
  (`PreviewTopicCut`, §9.5) is where to check it before anything is written.
- Not verified: the bytes-to-tokens estimate in §2, and that a shipped desktop loses a
  draft on a rollover (read from `sync_board`, not run).

## 17. Step 2 notes (engine)

Branch `cypher/runtime-refactor-segments`, commit only, 2026-11-28.

### 17.1 Commits

| Commit | What |
|---|---|
| `74278142` | `proto: workspace topics interface`: §12.1–12.5 as written (`bot_topics.rs`, the vector, the `/topic` row, RPC constants, Mutate variants, stubs) |
| `1fdfd143` | the engine: §13.2 items 2–10 (`crates/engine/src/bots/topics.rs` + `topics/{rollover,forward,digest,decisions,summary,search,migrate}.rs`, `host/doc_host/topics.rs`) and its tests |
| `13f196ad` | Runtime: the chat grants seed (`pi-runtime/policy/grants.ts` `seedGrants`, `core.ts`, `grants-seed.test.mjs`) |
| `f919e038` | a `/topic` that raced the rollover into a closed topic is answered there; the carry-over test |

No interface change after `74278142`: `bot_topics.rs` and `workspace-topics-v1.json` are as
committed there. The RPC replies are the shapes of §12.3 (`DigestReply`, `PreviewReply`,
`SearchReply` in `bots/topics{,/search}.rs`); `GetTopicDigest` answers `{"text": null}` for a
topic without a digest, never an error.

### 17.2 Built, and where it differs from the design

All of §3–§9 is built on the host, with these differences (each the smallest change that
kept §12):

- **The per-turn block skips notice turns.** A `bot-event-` turn (a job ended) and a
  `bot-answer-` turn (a late answer) are themselves the news; the owner's next turn carries
  the block. §5.1 listed them. Twelve existing tests matched those turns' prompts by their
  start, and the block would mostly have repeated the notice.
- **A first turn with nothing to say gets no block** (unless it carries the end of the
  previous topic). §5.1 said "always on the topic's first turn"; an empty block ("nothing
  running") only cost tokens.
- **"Changed" is about state.** The block is resent when its state lines (plans running,
  waiting for approval, Needs you, decisions changed) differ from the last one sent, or
  when it has news (something ended since the last block, the previous topic's summary
  arrived). Hashing the whole text resent an unchanged block as soon as a one-shot line
  dropped out. A decision a block named new and the owner then undid is reported as undone
  (`DigestFile.announced`).
- **The per-turn block replaces the turn note** (`bots::turn_note`, "[Cypher: where your
  plans stand now …]") in a workspace's current topic: it says the same and more. Without
  the topics host (bare tests) the turn note stays. `bots/agents.rs`
  `owner_turns_learn_where_their_plans_stand` asserts the new block.
- **Quiet is counted from the topic's opening at the earliest** (`due(…, opened_at, now)`):
  idle uses `max(last owner message, openedAt)`, the soft size `max(last entry, openedAt)`.
  Engine fixtures (and a device with a wrong clock) write owner messages dated 1970; without
  this every such workspace rolled over at once.
- **Retries:** after the first failed close pass 15 min, after the second 1 h, the third
  failure writes the fallback. §7.4's "6 h" would be a fourth attempt; "after the third
  failure" wins.
- **The close pass runs on the bot tools profile**, not the memory-pass one:
  `RunProfile::Bot` with exactly `read_history`, `record_decision`, `finish_topic`, its chat
  marked `Chat.memory.topic` (hidden on shipped clients as planned). A memory pass's profile
  only loads the memory tools; `read_history` comes from the memory extension, which the
  pass gets with an empty memory section (`History::Topics`: its topic and the one before,
  nothing else). `Memory::run_env` ignores topic passes.
- **After `revertTopicMigration` the workspace rolls over only on `/topic`** (host-local
  marker `<store>/topics/<botId>.reverted`): otherwise the long legacy doc closed again by
  size at the next quiet quarter hour. `revertTopicMigration` runs on the host only (Mutate
  is not forwarded; another device gets "Only the workspace's host can undo its topics.").
- **`/topic` that lands in a closed topic** is applied there ("A new topic started
  already.") instead of forwarded, which would have closed the topic that just opened.
- **`retryBotTopicSummary`** writes `summaryState: pending` (and clears `pass`) from any
  device, like other owner edits of host rows: the host may overwrite it with its own state
  a moment later, which only means one more pass. There is no `failed` state; a `done` row
  may be summarized again.
- **Decisions:** ids `d-<10 hex>`; a quote needs two non-space characters after
  normalisation; normalisation also reads curly quotes as straight ones.
- **Fallback summary:** title = the first owner message (≤ 80), summary "N messages,
  27 Nov 08:40 – 22:05 UTC. Plans: …. Ended: …." from rows.
- **Sizes are snapshot bytes** (`DocHost::doc_bytes`: the exported snapshot, cached per
  doc version), which Loro compresses: repeated text weighs far less than its length.
- Files beyond §13.1: `crates/engine/src/host/doc_host/topics.rs` (forwarding, seal
  checkpoint, promote-or-open), `crates/engine/src/memory/tool.rs` (range-aware
  `read_history`, labelled `search_history`), `crates/engine/src/host/workspace_host.rs`
  (`batch`), `crates/engine/src/session/engine.rs` (`TopicsHook`: `/topic`, the blocks, the
  pass env, the seed), `crates/harness/src/{lib.rs,pi/spawn.rs}` (`permission_seed` →
  `CYPHER_PERMISSION_SEED`), and in the interface commit one-line struct-literal and
  match-arm additions in `crates/ui` (no behaviour).

### 17.3 Settings a new topic carries (§3.6 audit)

| Per-chat setting | Where it lives | Carried |
|---|---|---|
| Harness, model, thinking, model options (Fast mode), permission level | `ChatConfig` on the chat row | yes, the whole config (test `a_new_topic_carries_the_settings_and_not_the_session`) |
| Runtime (native Claude) | `Chat.runtime` | yes |
| Folder, project | `cwd`, `spaceId` | yes |
| Permission level file | `<agent dir>/…/level` per chat, written from the config at spawn and on live changes | follows the config |
| "Allow for this chat" grants, Pi | Pi session entries `cypher-permissions.grant`/`.revoke` | yes: `<store>/topics/<chat>.grants.json` → `CYPHER_PERMISSION_SEED`, imported once by the next Runtime |
| "Allow for this chat" grants, native Claude | the policy sidecar | **no** (not read; a topic may ask again once) |
| `/scripts` on/off | Pi session entry `cypher-codemode.state` | **no**: a new topic starts at the default |
| `/explain` on/off | the explain extension's session state | **no**: starts off |
| Translation | device-wide `translation.json` | nothing per chat |
| `/goal`, `/orchestrate` | refused in workspace chats | — |
| Run state (session id, branch, checkout, last message, unread) | chat row | never |

### 17.4 `bot.chat_id` audit (§13.2 item 11)

Every engine use means "the current topic", which is right for each:
`bots/notice.rs` (posts and notice turns land in the current topic), `bots/network/host.rs`
(late answers), `bots/work/{host,coordinate}.rs` (a plan's settings from the workspace
chat), `bots/work/bodies.rs` (plan-body pruning writes only the current doc, so closed docs
stay at their seal), `bots/memory/host.rs` (routine threads copy the workspace chat's
config), `bots/{tools,memory,activity}.rs` (`bot.chat_id == chat.id || !marker.is_main()`:
a closed topic is `Segment`, never main, and never runs), `bots/shortcuts.rs` (shortcut
tools in the current topic only), `rpc/files.rs` (the workspace's file roots for its current
chat; a closed topic is read-only history), `workspace_host/entities.rs` (a rename retitles
the current topic; closed ones keep their summary title). What needs "this workspace's
chats" already uses the marker: `RegistryDoc::delete_bot`, `History::Workspace`, the index,
`topic_chats` (search).

### 17.5 Tests

| Suite | Passed / failed / ignored |
|---|---|
| `cargo test -p cypher-proto -p cypher-doc` | 304 / 0 / 0 (incl. `topics_vectors` 10, the forwarded-command signing test) |
| `cargo test -p cypher-harness` | 203 / 0 / 0 |
| `cargo test -p cypher-engine --lib` | 498 / 0 / 2 |
| `cargo test -p cypher-engine --test it` | 403 / 1 / 2 in each of two full runs, a different test each time (§17.6); `bots::topics` 20 / 0 / 0 in five runs |
| `node --test crates/harness/src/pi/bot-tools.test.mjs` | 8 / 0 |
| `npm test` in `pi-runtime/` | 620 / 0 / 0 (incl. `policy/grants-seed.test.mjs` 3) |
| `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all --check`, `check-doc-links.py` | clean |

`bots::topics` covers §13.3's rows: idle on Pi and native Claude (fresh session: no resume
id, the grants seed), waiting for a run / a question / a pending command, a short day, soft
and hard size (with the verbatim tail), `/topic` (idle, during a run with the notice and
the first message as the owner's words, refused during a question), forwarding (Run and
Steer forwarded with `forwardedFrom`, agent-authored and RespondInput rejected, Stop a
no-op, a raced `/topic`, the closed transcript untouched), live plans moving (row and body),
the seal's version, resume after a kill at each step 2–7, the digest from rows (Pi and
Claude, `GetTopicDigest`), the changed-only block, decisions (CJK quote, refusals, supersede,
edit and undo reaching the next frozen block, retention), the close pass (finish_topic and a
caught decision, three silent passes → fallback, retry), search (`SearchWorkspaceHistory`
with UTF-16 matches, labelled `search_history`, `read_history`), migration (14 days, 2,100
entries: every entry once and in order, a range read alone, undo), idempotence, resume after
a kill at each step 2–8, deletion, `/topic` offered only in a workspace chat.

### 17.6 Not built, not checked

- The seal's checkpoint POST (`DocHost::seal_checkpoint`) has no test: the engine tests have
  no fake chat2 Edge; `a_closed_topic_is_sealed` checks the version only (`checkpointSeq`
  stays `None` without an Edge). Closed topics whose checkpoint failed retry once per engine
  run.
- `PreviewTopicCut` was not run on the owner's real chats (that needs reading the
  production store, an escalation this step didn't have).
- Step 3's asks (workspace-segments-clients.md §4): the decision tools are not in
  `cypher_proto::view::bot_tool_kind` and `tool-kinds-v1.json` (adding a `BotToolKind`
  variant breaks the desktop's exhaustive icon match, step 3's file), and there is no
  `labels` section in the vector; both clients keep their own mapping and wording.
- Native Claude topics don't carry chat grants; `/scripts` and `/explain` states don't
  carry (§17.3).
- Two tests failed once each in a full parallel `--test it` run and passed twice alone;
  neither touches topics, neither was rerun against `017999a1`:
  `bots::work::approvals_gate_tainted_threads_and_others_sessions` (asserts the activity
  row right after the approval row, which the host writes second) and
  `sync::local_profiles::signing_in_does_not_activate_sync_for_the_running_local_profile`
  ("the edge is unreachable" from its own local stub server, under load in the sandbox).

## 18. Step 4 part A notes (the halves together, gates, migration on a copy)

Branch `cypher/runtime-refactor-segments`, commit only, 2026-11-28.

### 18.1 Commits

| Commit | What |
|---|---|
| `bcaaf4c4` | `record_decision`, `list_decisions`, `finish_topic` in `cypher_proto::view` (`BotToolKind`, chips, turn-summary phrases), the doc keeps the field each chip names (`cypher_doc` `KEPT_INPUT`), `tool-kinds-v1.json` rows with an optional `chip`; the clients' local mappings go |
| `3ae2d8d1` | the card and divider wording in `cypher_proto` (`topic_span`, `topic_divider_label`, `topic_divider_reason`, `topic_quiet_words`, `topic_messages_label`, `topic_decisions_label`) and the vector's `labels` section, read by proto, desktop and iOS |
| `a6d5275d` | `migration_keeps_every_message` checks the clients' assumptions; `bots::topics::copy::migrate_a_copy_of_real_data` (`#[ignore]`d, env-driven) |
| `074a55a6` | the staged registrations test names the three tools added since its snapshot (the packaging failed on it) |

### 18.2 Where the two halves disagreed

- **Decision chips had no detail.** Step 3 mapped `record_decision` to "Decision recorded ·
  <decision>", but `sanitize_tool_call` drops every unknown tool's input, so the doc never held
  the decision and the chip's detail was always empty. The doc now keeps one field per tool
  (the decision, a decisions query, a topic's title; the owner's quote and the summary still
  drop), as it did for `codemode` and `tool_search`. `list_decisions` reads "Checked decisions"
  (the Runtime label), not step 3's "Decisions · all"; `finish_topic` (the close pass's tool,
  missing from both clients) reads "Summarized topic · <title>".
- **Card wording was written twice**: now `cypher_proto` and a Swift twin, both pinned by
  `labels` (including a local day spanning two UTC days).
- **Checked and found to agree** (`workspace-segments-clients.md` §4 item 3), now asserted in
  `migration_keeps_every_message`: the topic post's `segmentId` is the new chat and its
  `prevSegmentId` the last range; every search hit in the legacy doc names the range holding
  its entry (`entryId` inside `range`); `GetTopicDigest` answers `{"text": null}`; the closed
  marker is `thread: segment`. `retryBotTopicSummary` is built (step 2), not a stub. Search
  hit and reply shapes, the digest reply, the four Mutate ops and `topics` on `updateBot` / a
  registry update match on both clients. The Edge accepts the two new kinds (it checks a kind's
  pattern only, `registry-core.ts` `KIND_RE`).

### 18.3 Gates

| Suite | Passed / failed / ignored |
|---|---|
| `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `check-doc-links.py`, `swift-format lint --strict` (Cypher, CypherTests, CypherUITests) | clean |
| `cargo test --workspace --all-targets` (sandbox) | all green except `--test it` 403 / 1 / 3 |
| `cargo test -p cypher-engine --test it` (outside the sandbox) | 403 / 1 / 3 |
| `cypher-ui` lib | 1307 / 0 / 1 |
| `npm test` in `pi-runtime/` | 620 / 0; `bot-tools.test.mjs` 8 / 0; `scripts/check.sh runtime` the same |
| `scripts/package-pi-runtime.sh` (every staged suite) | 450 / 0 after `074a55a6` |
| CypherTests, simulator 8271FE85 | 796 / 0 / 0 |

The one `it` failure in both full runs is
`sync::local_profiles::signing_in_does_not_activate_sync_for_the_running_local_profile`
("the edge is unreachable" from its own local stub). It passes alone (once in the sandbox,
three times outside), and this branch touches nothing in `crates/engine/src/sync`, `auth.rs`
or `tests/it/sync` except one struct-literal line in `workspace_sync.rs`: not this branch's.
`bots::work::approvals_gate_tainted_threads_and_others_sessions` passed in both full runs and
three times alone. `apps/edge` is unchanged since `017999a1`.

Runtime archive: `~/.cypher-development/runtime-segments/package/cypher-pi-runtime-1.5.2.6-macos-arm64.tar.gz`
(sha256 `942b79ec…0a9260`, `minimumCypherVersion` 0.4.11). The engine fetches
`$CYPHER_PI_RUNTIME_BASE_URL/manifest.json`, but the package writes
`cypher-pi-runtime-1.5.2.6-macos-arm64.json`, so whatever serves the directory must answer
`manifest.json` with that file. The version is the shipped 1.5.2.6; an engine that already
has 1.5.2.6 installed may keep it.

### 18.4 The migration on a copy of the owner's cypher workspace chat

A read-only `.backup` of the installed app's store, one chat imported with its workspace's
rows into a fresh local engine (no Edge, recording harnesses):
`~/.cypher-development/runtime-segments/migration/` (`docs-copy.sqlite3`, the engine's data
dir `copy/data`, numbers in `copy/report.json`).

The doc: 3.73 MB stored (snapshot + 944 deltas), 3.78 MB as one snapshot, 496 entries (225
from the owner's side), 17 Nov to 28 Nov. Timings: import 7.2 s (merging the deltas), each
`PreviewTopicCut` about 36 ms, migration up to the kill 99 ms, engine restart 0.5 s, resume
48 ms, a further tick 79 ms writing nothing (row shapes and chat count unchanged).

Ranges at the 6 h default (bytes = the cut's text estimate, about 2.1 MB in all):

| n | from – to (UTC) | entries | owner msgs | bytes |
|---|---|---|---|---|
| 1 | 17 Nov 05:54 – 18 Nov 14:46 | 30 | 15 | 180,116 |
| 2 | 20 Nov 03:49 – 06:03 | 19 | 8 | 43,875 |
| 3 | 22 Nov 03:15 – 18:27 | 91 | 29 | 322,243 |
| 4 | 23 Nov 00:45 – 23:41 | 46 | 13 | 163,365 |
| 5 | 24 Nov 01:33 – 04:41 | 18 | 6 | 59,028 |
| 6 | 24 Nov 10:44 – 19:31 | 48 | 15 | 165,407 |
| 7 | 25 Nov 02:27 – 17:02 | 94 | 32 | 387,939 |
| 8 | 26 Nov 02:12 – 18:17 | 73 | 29 | 433,991 |
| 9 | 27 Nov 02:13 – 28 Nov 15:54 | 77 | 31 | 299,120 |

The union of the ranges is every entry once and in order. The new current topic is seq 10,
with one topic post, and the old chat's marker is `segment`. The kill after step 5 left the
rows written and the chat moved, and the resume finished steps 6–7. 56 chat grants were
carried.

Idle choices: **2 h → 15 ranges, 6 h → 9, 12 h → 4, 24 h → 3**. At 12 h and 24 h the week of
22–28 Nov becomes one range (385 / 447 entries, about 1.6 / 1.8 MB), because the owner never
paused 12 h that week. 6 h gives one topic per working day (18–94 entries each). That
supports the 6 h default (Q1).

The digest the new topic's agent starts with: "this is topic 10", the five newest ranges by
date (summaries not written yet; `read_history` reads them), "4 earlier topics:
search_history finds them", and a pointer to memory. With no titles yet each line reads
`Topic 9 · 27 Nov 02:13–28 Nov 15:54 UTC · "Topic 9"`, which repeats the name until the close
passes write titles.

Rig artifacts in the copy, not migration behaviour: the private engine's plan coordinator ran
the three live plans (moved correctly to the new topic) on recording harnesses and marked
them done. That pushed the work host's existing retention prune (`KEEP_FINISHED_WORK`) to drop
the three oldest settled plans. The close passes fail on recording harnesses and stay
pending. A dev instance seeded from `copy/data` therefore shows those plans as done.

### 18.5 Left for part B

Serve the archive with a `manifest.json`. Seed the dev instance from the copy, or rerun
`migrate_a_copy_of_real_data` into a fresh dir. A dev instance with a real model will run up
to nine close passes over the owner's text (Q6). Look at the cards, dividers, History and
Decisions on both clients. The seal checkpoint POST (no fake Edge) is still untested.

## 19. Step 4 part B notes (live on the desktop and the iOS simulator)

Branch `cypher/runtime-refactor-segments`, commit only, 2026-11-28 (20:00–22:10 UTC). Screenshots:
`~/.cypher-development/runtime-segments/shots/` (`s*` desktop, `ios-*` phone; `*.txt` are the
phone's element dumps); helper scripts and logs: `~/.cypher-development/runtime-segments/partB/`.

### 19.1 Setup

- Private instance `runtime-segments` in **dev** mode (`~/.cypher-development/dev-{engine,ui}-runtime-segments`),
  real Pi harness, built from this branch with `development,dev-capture`; a local Edge (`apps/edge`,
  `wrangler dev` on 127.0.0.1:27640, `node_modules` symlinked from the main checkout and removed
  after, with its `.wrangler` state); nothing dialled a remote Edge.
- Runtime: part A's archive, byte for byte, served by `python3 -m http.server` on 127.0.0.1:27721
  with the package's `cypher-pi-runtime-1.5.2.6-macos-arm64.json` as `manifest.json`
  (`minimumCypherVersion` lowered to 0.4.10 in that copy only: this build is 0.4.10). A fresh
  engine data dir installed it through `InstallPi`; the installed `policy/grants.ts` is
  byte-identical to the archive's (the grants seed).
- Two workspaces: **Haiku desk** (the owner's Claude subscription, Claude Haiku 5.5 at Low, native
  runtime) and **Mock desk** (mock harness; replies from `CYPHER_MOCK_RULES`). Synthetic content
  only; the real-data copy of part A was not opened. Short idle: the per-workspace setting itself
  (`updateBot` `topics.idleMinutes` 2 and 1 over RPC; the clients offer 2 h–24 h), so no env
  override was added. About 15 short Haiku turns and 7 close passes in all.
- Phone: the CypherDev bundle built from this branch on the iPhone 18 Pro Max simulator
  (`8271FE85-…`), driven by `ScreenshotRigUITests` (scheme `CypherUI`); shots by the rig or
  `simctl io screenshot`.

### 19.2 Checklist

*Seen* = observed live (screen, or the engine rows/logs named); *tested only* = covered by tests.

| # | Item | Result |
| --- | --- | --- |
| 1 | Rollover by idle and by `/topic` / New topic; folded card; divider | **Seen, both clients.** Idle: Mock desk after 1 min (`s04-mock-rollover-idle`: card "Topic 1 · 28 Nov 20:09–20:10 · 11 messages · Summarizing… · Show conversation · 1 decision", divider "New topic · Sat 28 Nov, 20:11 after 1 min quiet"), Haiku desk after 2 min (`s08-haiku-topic2-answers`). `/topic` typed on the desktop (greyed at first, `s10-slash-topic-menu`, §19.3 d′; after the fix `s13-slash-topic-enabled`, `s14-desktop-topic-command-rolled`), the header's New topic (`s15-new-topic-button-hover`, `s17-summarized-card`), New Topic from the phone's workspace menu (`ios-06b-workspace-menu`, `ios-08-new-topic-from-phone`, also seen on the desktop as "you started it"). Phone timeline: `ios-04-haiku-topic3`. The seal's checkpoint POST (untested in part A) ran against the local Edge on every rollover ("topic sealed with a checkpoint … seq_covered=…"). |
| 2 | The new topic's digest: a running plan and a recorded decision | **Seen.** Haiku recorded the owner's decision live with `record_decision` ("Recorded: Atlas ships on Friday, not Monday (decision d-b67c203e18)", `s07-haiku-topic1`); the divider's "What the agent started with" shows the frozen block with it (`s06-mock-digest-open`). A running plan is, by design, in the per-turn block, not the frozen one (§5.1): the mock's rule matched `[Workspace now,` + `Plans running: "Cache sweep" (step 2 of 2` in the turn's prompt and answered "BLOCK SEEN" (`s05-mock-topic2`); Haiku answered "Waiting for approval: Launch checklist" from the block. Fixes found here: §19.3 a, b. |
| 3 | The model answers from the digest and from search | **Seen** (Haiku, native). "Without looking anything up": the ship day with the decision's id and words, and the plan waiting for approval, no tool calls. "Quote my exact words" about something only said in topic 1: `search_history` then `read_history`, the exact sentence (`s08-haiku-topic2-answers`, chips "Read 1 session · searched 1 time"). |
| 4 | A folded topic opened, loaded lazily | **Seen.** Desktop: the panel opens the topic's transcript (`s09-desktop-folded-topic-panel`; the engine joined the closed topic's room on open). Phone: the board page pulled the doc over HTTPS (`GET /chat2/<id>/rows` + `/checkpoint`) — and then hung for most topics (§19.3 f); after the fix `ios-18-mock-topic1-page-fixed`, `ios-11-topic1-page`. |
| 5 | History search jumping to an old message | **Seen.** Desktop: History panel, hits grouped by topic, words in bold (`s18-desktop-history-search`); a hit in topic 1 opens its panel at the message with the find highlight (`s19-desktop-history-jump`). Phone: `.searchable` list (`ios-22-history-search`), a tap opens topic 1's page at the message (`ios-23-history-jump`). |
| 6 | Decisions page: edit and undo on each platform | **Seen.** Desktop: Edit (`s21d`, `s21f`, failed first: §19.3 e), Undo, "Undone (1)" (`s22-desktop-decision-undone`). Phone: context menu → Edit alert → Save (`ios-26a`, `ios-26b`), Undo (`ios-27b`), "Undone (2)" (`ios-27c-undone-list`); each edit and undo reached the engine's row (`edit`, `undo` fields read back over RPC). |
| — | The close pass on a native Claude workspace | **Failed, then fixed and seen** (§19.3 c, d): all four Haiku topics got titles and summaries; one caught a decision from the topic (source "from the topic's summary"). The mock workspace's passes ended in the engine's fallback after three tries, as designed (`ios-18`). |

### 19.3 Fixes (commit only)

| Commit | What |
| --- | --- |
| `24cef283` | **a.** An untitled topic is named once in what the model reads: the digest line, `search_history`'s labels and the close pass's request said `Topic 9 · … · "Topic 9"`. Tests: digest units (untitled, titled), `search_reaches_every_topic`. |
| `8c84c16a` | **b.** The new topic's digest named the topic just closed by a bare day (`Topic 1 · 28 Nov`): the digest is written (step 3) before the closed row's dates are published (step 4). It now reads them from the doc. Test: `idle_gap_starts_a_new_topic` (fails without). |
| `d23c0a31` | **c.** A close pass (and a memory pass, same code) ran on Pi with the closed chat's model id; a native Claude chat's id is Claude Code's, so every pass failed "No API key found for the selected model". `memory::passes::pass_launch` carries the source chat's runtime (harness + `claude-sdk` marker). The ended pass's reason is now logged. Tests: `a_pass_runs_on_its_sources_runtime`, `idle_gap_starts_a_new_topic` asserts the pass ran on Claude Code for a native workspace (fails without). |
| `076a3af6` | **d.** The agent socket answered `BotTool` only for a workspace's own chats, so a close pass's `record_decision` / `finish_topic` were refused ("Workspace tools answer only a workspace's own runs on this device") on every runtime: no topic had ever been summarized outside the test rig, whose harnesses called the full RPC. A close pass's chat (`memory.topic`) is now let through (its handler allows only its tools). The topics rig now reaches its tools through `agent_rpc_service()` (four tests failed that way before the fix). |
| `82b28127` | **e.** Desktop Decisions: Edit did not focus its field (typing went nowhere) and Enter did nothing; now focused, Enter saves. Test: `the_decisions_page_edits_undoes_and_restores` (focus asserted, saves by Enter). |
| `b87653d0` | **d′.** `/topic` was greyed in every `/` menu, the workspace's own chat included: neither client named its chat in `ListCommands`, and without a chat the host greys `/topic`; a typed `/topic` + Enter then did nothing on the desktop. Both clients now send `chatId` (desktop `list_commands_params`, the cache keyed by host and chat; iOS `WorkspaceStore.listCommandsParams`). Tests: `list_commands_params_name_the_chat`, `testTheListingNamesTheChat`; seen enabled on both (`s13-slash-topic-enabled`, `ios-05-slash-topic`). |
| `912b48e3` | **f.** iOS: an earlier topic's page hung the app at "Opening the topic…" (main thread at 100 %, `TranscriptView: __scrollPosition changed` every ~3 ms in SwiftUI's change log). The page had no composer to report the transcript's bottom line, so every geometry change re-jumped to the last row. The page reports its bottom edge as `SessionView` and `SideChatSheet` do. Seen fixed on three topics; no automated test (a SwiftUI layout loop; the demo data has no topics). |
| `586cfde2` | A fallback summary lower-cased the ended plan's title (`"quarterly cleanup" done`). Unit test. |
| `47e8a055` | `/topic` in a topic where nothing has been said closed an empty topic (an empty card and a close pass over nothing); it now answers "This topic is new: just write here." Test: `owner_topic_command`; seen (`s23-empty-topic-command`). |

### 19.4 Seen, not fixed

- The desktop's History jump highlights only the query's first word ("teal" of "teal banner").
- A card's "N decisions" counts undone ones too.
- A card waiting for a retry after a failed pass still says "Summarizing…", and "Summarize again"
  is refused while it waits ("already on its way").
- A close pass may record a fact as a decision ("The venue … is the Harbor Room", from the
  topic's summary); the model's call.
- iOS: the Haiku workspace's composer first showed "Couldn't load models · Retry" (Pi's cold
  `ListModels` took 9.8 s); Retry worked. Pre-existing; the polish branch's catalog retries cover it.
- `BotThreadPage` (a hidden thread, read-only) hosts the transcript the same way the topic page
  did; it was not seen hanging and was left alone.
- Deleting a native Claude workspace leaves its Claude Code transcripts in `~/.claude/projects`
  (decision D2); this run's were removed by hand.
- One full `--test it` run failed `sync::local_first::online_runtime_shutdown_stops_edge_workers_and_retires_the_graph`
  (passed twice alone; nothing in `sync` changed), another the two known flaky ones of §18.3
  (both passed alone).

### 19.5 Verification

- `cargo fmt --all --check` clean; `cargo clippy -p cypher-engine -p cypher-ui --all-targets -- -D warnings` clean.
- `cargo test -p cypher-engine --lib` 501 / 0 / 2; `--test it` 403 / 1 / 3 (the flaky test above),
  `bots::topics` 20 / 0 / 1 after every engine fix; `cypher-ui` lib 1308 / 0 / 1.
- CypherTests on `8271FE85` 797 / 0 / 0; `swift-format lint --strict` clean on every Swift file changed.
- Not rerun: `npm test` in `pi-runtime/` and the package (no Runtime file changed), the other crates.
- The memory-pass half of `d23c0a31` is tested only (no memory pass ran live).

### 19.6 Facts in the brief that did not hold

- "Local mode": the phone needs the dev profile's Edge; the instance ran in dev mode against a
  loopback Edge (as in commands.md §12.6).
- "Add a debug-only env override if no short idle setting exists": the workspace's own setting
  takes any number of minutes over `updateBot`; none was needed.
- "The digest at the new topic's start shows a running plan": running plans are in the per-turn
  block, not in the frozen block the divider shows (§5.1); checked through the turn's prompt.
- The `Topic 9 … "Topic 9"` repetition was in three places, not only the digest (§19.3 a).
- Cleanup: both workspaces were deleted through the engine (`deleteBot`; 0 chats left), the
  instance, the file server and the local Edge stopped, the CypherDev app closed; the simulator
  was already booted and stays booted.

## 20. Step 4 part C: merging the integration branch (2026-11-28)

`cypher/runtime-refactor` (the polish plan at `2c849b88`: Needs you answers every question kind,
blocked goals in Needs you, the model picker, the `/compact` notice, the Runtime plugin rule; see
commands.md §13–§14) merged into this branch as `79dbd601`. It was a merge commit, not a rebase.

### 20.1 Conflicts and how they were resolved

- `apps/ios/Cypher/Sync/WorkspaceData.swift`: both sides added methods to the same
  `WorkspaceData` extension (the topic RPC defaults; polish's three-argument `setChatGoal`). Both
  were kept.
- `crates/ui/src/shell/tests.rs`: both sides appended window tests and added a field to a
  `SessionAsk` literal. Every test was kept. Polish's new `SessionCommandEntry` literal gets the
  `forwarded_from: None` that topics added (it is in the merge commit, so the merge builds).
- Checked with no change needed: the commands table and `commands-v1.json`, `tool-kinds-v1.json`,
  `BotToolKind`, `ListCommands`' `chatId` and the staged registrations snapshot (polish touched
  none of them). In `scripts/package-pi-runtime.sh`, polish's plugin rule applies to our policy
  change as it is (no dependency added). The coordinator and owner words merged automatically.

### 20.2 The semantic clash, fixed in `e658bbfc`

Polish puts a blocked goal on the session row's `asking` while the row's status stays idle
(commands.md §14.5). Topics read only the status. So the digest's Needs you list missed a plan
session's blocked goal. Rollover's "nothing closes while the chat asks" (and `/topic`'s refusal)
also missed any ask that the status did not show. A blocked goal cannot sit in the workspace chat
itself, because goals are refused there.

- **Fix.** One rule, `rollover::row_asks`: the row's `asking`, or the status from a host that
  writes none. It feeds the rollover facts, the open-question check and the digest. The per-turn
  block says "a plan session's goal is blocked (in …)" for a goal ask.
- **Tests.** Unit `a_row_asks_by_its_asking_or_its_status`; the turn-block unit test's
  blocked-goal case; it `bots::topics::a_blocked_goal_in_a_plan_session_needs_the_owner`. In that
  test, a blocked goal is written to a plan session's doc, boot recovery derives the ask, and the
  workspace turn lists it.

### 20.3 Gates after the merge

| Gate | Result |
| --- | --- |
| `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test --workspace --all-targets --no-fail-fast` | 3019 passed, 1 failed, 12 ignored |
| … engine lib / `--test it` | 504 / 0 / 2 · 406 / 1 / 3 |
| … cypher-ui lib | 1324 / 0 / 1 |
| `npm test` (pi-runtime) · `bot-tools.test.mjs` | 622 / 0 · 8 / 0 |
| Runtime packaging (full, macOS arm64), `package-merge/` | packaged 1.5.2.6, staged suites 452 / 0 |
| `python3 scripts/ci/test_release.py` | 73 OK |
| `swift-format lint --strict` (Cypher, CypherTests, CypherUITests) | clean |
| CypherTests, simulator `8271FE85` | 812 / 0 |
| `check-doc-links.py` | clean |

- The one failure was the known flaky
  `sync::local_profiles::signing_in_does_not_activate_sync_for_the_running_local_profile` ("the
  edge is unreachable" under load). It passed when rerun alone.
- No sandbox-only failure came up, so `--test it` did not need an escalated rerun.
- Edge tests were skipped because nothing under `apps/edge` changed since `017999a1`.
- The package's metadata derives its `plugins` from the archive, polish's rule: pi-devin,
  better-compaction, codex-tools, provider-newapi and web-search.
