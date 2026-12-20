# Moving a workspace to another device

A workspace can move from its current host device to another online desktop or
headless device of the same account **in place**. The workspace keeps its id,
name, instructions, capabilities, memory, decisions, shortcuts, routines,
plans, activity log, network connections, and past topic history — only the
host device changes, and a fresh topic opens on the new host to carry the
conversation forward.

For moving ordinary project chats rather than a workspace, see
[Moving sessions](session-migration.md).

## Moving

- **Desktop**: open the workspace's **Settings** → **Move to another device…**.
- **iPhone / iPad**: open the workspace's **Settings** → **Move to another
  device…**.

Pick an eligible destination host. Only desktop and headless devices on the
same account can host a workspace (phones and tablets can start a move, not
host one), and the destination device must be online. The entry is disabled
when no other online desktop host is available or while the workspace is busy.

Moving a workspace requires sync (a signed-in account with at least two
desktop or headless devices).

## What transfers automatically

| Asset | Behavior on move |
| --- | --- |
| Workspace identity & settings | Preserved in place (`name`, `instructions`, `capabilities`, `paused`, `scope`, or an optional updated `scope` passed with the move). |
| Workspace memory (`/workspace`) | `MemoryStore.hostDeviceId` switches to the new host. During the move the destination engine eagerly pulls the memory doc (and its archive room when populated) so the Memory view and the first turn on the new host see `/workspace/MEMORY.md` immediately. |
| Decisions, shortcuts, routines, plans | Stay attached to the workspace id and sync via the registry. Live plan bodies are copied into the new topic doc. |
| Topic history | The closing topic is sealed as a closed `botSegments` entry and stays readable and searchable in history (`search_history` / `read_history`). |
| Activity log | Preserved, with a new `hostMoved` entry (`Moved workspace host from <old> to <new>`). |
| Workspace network (`BotRoom`) | Existing peer connections and invites keep working without re-inviting: the destination backfills/keeps `botRoomId`, publishes itself as the new host, and the previous host stops polling and publishing. |

## Fresh topic and context handoff

Rather than copying harness-local session files across machines, moving a
workspace performs a clean topic rollover:

1. The current topic chat on the previous host is closed (`state: closed`) and
   queued for its close-pass summary if it has messages.
2. A fresh main topic chat (`Bot.chatId = newChatId`) opens on the destination
   host with `SegmentReason::HostTransfer` (`"moved to a new host"`), an
   opening handoff post (`Workspace moved from <old> to <new>…`), and a new
   state digest (`GetTopicDigest`) carrying prior-topic pointers, active
   decisions, and recent tail turns.
3. `Bot.migratedAt` is stamped and used as a notice watermark so pre-migration
   finished plans and routines are not re-announced on the new host's empty
   notice ledger.
4. Routine and peer threads check their chat's `deviceId` and start fresh
   threads on the new host instead of dispatching on the old one.

## What stays on the old device

- **Private workspace folder files**: the workspace's private folder on the
  previous host is not copied; the destination creates a fresh private folder
  (`0o700`).
- **Host-local permissions and harness sessions**: device-local permission
  rules and local Pi/Claude/Antigravity session files remain on the old host;
  the new topic starts a clean harness session on the destination.
- **Projects on the previous host**: if the workspace's `scope.projects`
  selects projects that live on the old host (or another non-destination
  device), **Work directly** cannot edit those remote folders locally. The
  move still succeeds and returns a warning listing the projects that live on
  another device (or you can adjust the project scope).

## Busy gates and offline takeover

- **Busy workspace** (`migrate_bot_busy`): a move is refused while the main
  workspace chat is running a turn, a `botWork` plan is running, or a
  workspace-targeted routine is running. Wait for them to settle (or stop the
  plan) and retry. A running project-targeted routine does not block a move.
- **Offline current host** (`migrate_bot_offline_host`): by default, moving is
  refused when the workspace's current host is offline. Confirming **offline
  takeover** (`forceOffline: true`) proceeds anyway and returns a warning that
  local files in the old host's private folder and any unsynced transcript
  updates on that offline device were not transferred.

## End-to-end encrypted workspaces

Encrypted workspaces ([End-to-end encrypted chats](../design/e2e-chats.md))
enforce fail-closed checks before committing:

- **Paired Noise link** (`e2e_requires_paired`): a relayed `MigrateBot` call
  for an encrypted workspace is refused on an unpaired plaintext relay link;
  pair the calling device with the destination first.
- **Unlocked destination** (`migrate_bot_e2e_locked`): the destination host
  must have its E2E keys unlocked.
- **No in-flight conversion** (`migrate_bot_e2e_converting`): neither the
  current topic chat nor the workspace memory store may be mid-encryption
  conversion.

When all checks pass, the new main topic chat is created encrypted from the
start and sealed registry fields (`name`, `instructions`) remain sealed while
plain host-routing metadata (`botRoomId`, `migratedAt`) updates atomically.

## Older engines and limitations

- **Older destination engines**: `MigrateBot` runs on the destination engine
  (forwarded by `targetDeviceId`). If the destination runs an older engine
  that does not implement `MigrateBot` (`method not found` / `unknown method`
  / `unsupported method`), the client reports that the destination device
  needs an update and leaves the workspace untouched.
- **Repeated move to current host** (`migrate_bot_already_host`) and unknown
  workspaces (`migrate_bot_not_found`) are rejected without side effects.

## How it works

1. The client sends `MigrateBot` (`{ targetDeviceId, botId, forceOffline?, scope? }`)
   addressed to the destination host.
2. The destination validates ownership, busy gates, E2E readiness, and the
   offline-host gate.
3. The destination concurrently pulls the closing topic doc and (when backed
   by a `memoryStores` row) the workspace memory doc and populated archive
   room best-effort so counts, tail turns, memory, and the first prompt are
   available locally.
4. The destination stages the new topic doc (opening handoff post + live plan
   bodies) unpublished, then commits the registry batch atomically: upserting
   the new main topic chat, updating `Bot` (`hostDeviceId`, `chatId`,
   `migratedAt`, `botRoomId`, optional `scope`), switching `MemoryStore.hostDeviceId`,
   re-marking the old topic chat as `segment`, recording the closed and open
   `botSegments`, repointing live `botWork.chatId`, and appending the
   `hostMoved` activity row.
5. Finally, the destination writes the topic digest, promotes the new chat
   doc, flushes the registry, and wakes the network, topic, and schedule loops.
   The previous host observes the registry change and stops hosting.

Related design docs: [Agent bots](../design/agent-bots.md),
[Workspace chat in topics](../design/workspace-segments.md),
[Memory](../design/memory.md). Code pointers: `crates/proto/src/bot.rs`,
`crates/engine/src/bots/migrate.rs`, `crates/ui/src/shell/bots/migrate.rs`,
`apps/ios/Cypher/Bots/Settings/BotSettingsSheet.swift`.
