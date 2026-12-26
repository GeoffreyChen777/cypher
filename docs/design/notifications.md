# Session-targeted mobile notifications

## Implementation

The implementation lives in the existing Cloudflare Worker, desktop app and iOS
client. There is **no separate APNs sender service**. Native Workers `fetch()`
calls APNs; `jose` signs ES256 provider tokens using Workers Web Crypto. Workers
have no functional `node:http2`, but that does not matter: a Worker's `fetch()`
reaches the APNs provider API (Apple answers with its own `apns-id` and
authentication errors such as `MissingProviderToken` / `InvalidProviderToken`),
and Web Crypto produces valid ES256 signatures.

Production sends are enabled by `NOTIFICATIONS_ENABLED = "true"` in
`apps/edge/wrangler.jsonc`, which also carries `APNS_KEY_ID` and `APNS_TEAM_ID`; the
APNs provider key is the `APNS_PRIVATE_KEY` Worker secret. Release iOS builds
carry the production push entitlement (checked by `scripts/ci/ios-verify.py`).
Source entitlements are not Apple Developer portal configuration.

## Behavior

The iOS Home menu opens **Notifications**. Preferences are shared within the
authenticated user/organization, with per-Project muting. Each session has one
last-used device target; important events are sent only to that target. There
is no Smart/Always/Off policy.

- Eligible events: completion, failure and waiting for input.
- Eligible sessions follow the desktop's chime and Dock badge rule
  (`Chat::is_user_facing`, `attention_count`): sessions the owner follows
  notify on all three. A session a workspace started notifies only when it
  asks, and stops counting once it works again (the owner usually answers in
  the workspace, which never opens the session). A workspace's hidden threads
  (work, routine, peer, routine-session, unknown kinds) and memory passes
  never notify or count as themselves; the Worker answers their host reports
  with `ignored: "hidden"` — except a plan's work thread, a routine's thread
  and a project routine's session, whose questions are announced through
  their workspace (below). A subagent chat is no more visible than its parent.
- **Workspaces.** A workspace's own chat has no project: its notices are filed
  under the workspace instead (`projectId` = the bot id, plus
  `workspaceId` = the same id), so it can be muted like a project. Any other
  project-less chat still never notifies (`ignored: "space"`). Everything on
  a workspace's **Needs you** card is announced as ONE `input` notice of that
  workspace's own chat, naming the item in `itemKind` / `itemId`: `plan`
  (a `botWork` row proposed and undecided; work id), `approval`
  (`botApprovals` pending; approval id), `review` (an incoming
  `botExchanges` row awaiting review; exchange id) and `asking` (one of the
  hidden threads above going `awaitingInput`; that thread's chat id). A
  record item is announced once, when its host creates it waiting or moves
  it into that state (a row first seen more than eight hours after it was
  made is a baseline); later syncs of the waiting item never repeat it. A
  thread's questions follow a session's rule (each question of a run once).
  Deciding the item anywhere, or the thread working again, withdraws a
  pending alert and the chat's unread mark when that mark is the item's. A
  workspace turn's "completed" never displaces a pending item alert. The
  iPhone reports a workspace's chat as the chat on screen while the
  workspace is frontmost (as it does a session), so being there reads its
  notices and makes that phone its target; the desktop doesn't, so a
  workspace chat with no target sends its alerts to every phone.
- No output-token, tool-call or progress notifications. Completions under 30
  seconds (`SHORT_RUN_MS`) are skipped when run duration is known, except
  `once` reminders (`eventKind: "reminder"`), which are exempt from
  `SHORT_RUN_MS` and suppressed only when their workspace is muted.
- **Routines and reminders.** Every routine failure notifies (`routine_failed`,
  gated by `failed`). A `once` reminder (`Schedule::Once`) always notifies
  (`reminder`, exempt from `SHORT_RUN_MS` and `completed`, suppressed only if
  its workspace is muted). Topic-scoped routine completions
  (`topicChatId != null`) notify (`routine_completed`, gated by `completed`).
  Standing workspace routine completions (`topicChatId == null`) are silent by
  default and gated by the opt-in `standingRoutines` boolean setting (default
  `false`). Routine notices set `itemKind: "routine"` and `itemId` to the
  routine id.
- Independent child results default off. A child asking for input can still
  notify. Child navigation resolves against actual synchronized chat records.
  A parent's async launch acknowledgement does not announce completion while
  its snapshot still contains running async children. The later aggregate
  terminal snapshot produces a fresh parent result (including child failure),
  rather than backfilling the old launch acknowledgement.
- An event waits about 10 seconds. Starting another run, resolving the question,
  archiving/deleting the chat or muting it can cancel the event.
- Entering the corresponding session on a foreground iPhone also counts as
  read, without waiting for transcript loading or a scroll-to-bottom. Once its
  authenticated activity report reaches the server, existing queued events for
  that chat are permanently removed; leaving the page does not requeue them.
  A fresh foreground report for the same chat also suppresses delivery while
  the user remains there. Opening Home/another chat, background reports, stale
  leases and duplicate/out-of-order reports do not read an event.
  Read cancellation returns concrete event IDs to iOS so a late foreground
  delivery can stay silent after navigation. It does not create a chat-wide
  "read forever" flag: events from later runs after leaving still notify.
  Activity sequences survive app relaunch; cancellation and activity remain
  isolated to the authenticated user/organization. Offline viewing cannot
  cancel a server event until a fresh online report arrives, and an already
  submitted APNs request cannot reliably be recalled.
- The target is updated by a real session open/view/send/answer action. A
  project-list view or presence heartbeat does not change it.
- When the last target is desktop, its target heartbeat expires after 45 seconds
  without a report (for example, the app closes before completion). The event
  then falls back to all valid iOS registrations for the account. A live desktop
  target does not fall back; an iOS target always remains unique.
- Same chat visible on iPhone is silent in-app; another page gets a short
  in-app banner. Background delivery uses a normal APNs alert.
- **Lock-screen content (Phase 1 — Scheme A).** Alerts carry structured semantic
  labels and source context, plus an optional sanitized project name
  (`spaces.name`, plain in E2E) for project sessions only (e.g.
  `cypher · High-risk approval needed`). Chat titles, workspace names
  (`bots.name`, sealed in E2E), prompts, commands, goal objectives/reasons,
  routine/plan titles and model output NEVER leave the host for Edge/APNs. Full
  decrypted context is rendered locally on Desktop banners and iOS foreground
  in-app banners. Phase 2 (an iOS Notification Service Extension) stays out of
  scope. See [Unified notification semantics (Phase 1)](#unified-notification-semantics-phase-1)
  below and `protocol/vectors/notification-semantics-v1.json`.

### App icon badge

- The badge is the number of **sessions with unread eligible important events**
  in the current user/organization, not a count of push attempts or messages.
  Repeated events in one session count as one. Short completions and disabled,
  muted or excluded child events do not add an unread session.
- Unread state is durable and separate from the delivery outbox: sending the
  alert or exhausting its short retry window does not mark it read. Opening
  that session on **any** device clears it, even if its alert has already been
  sent. Home does not clear all badges. Archiving/deleting a chat/project, or muting/disabling
  the corresponding event category, removes its unread contribution.
- The authenticated settings/activity responses include an absolute count and
  monotonic revision. iOS refreshes on foreground, applies read receipts, ignores
  older/foreign-account snapshots and clears the local badge on logout/account
  replacement.
- **Read anywhere, cleared everywhere.** Every client stamps the chat row's
  synced `lastSeenAt` marker when it shows a session (desktop and iOS mark the
  frontmost session live as new activity lands). When that marker reaches the
  event's host timestamp (`eventAt`, 2s clock slack), the Worker drops the
  chat's unread row, withdraws an alert still inside its delay and sends the
  badge-only update, so every phone follows a desktop read. An event whose
  session was already opened after it happened is never counted. The host
  bumps `lastMessageAt` when a run starts asking or fails, so questions and
  errors are new activity too; a read counts once it's looked at, not once
  it's answered. A subagent chat never appears on Home, so its unread row is
  also read by the parent's marker. Each settings refresh re-applies the rule,
  retiring rows whose marker moved before the Worker could observe it (reads
  from before seen markers reached the Worker).
- Alerts carry `aps.badge`. A separate coalesced, retryable **badge-only** APNs
  payload sends absolute counts (including zero) to all valid iOS registrations
  in the account. It has no alert text or sound; important **alerts** still follow
  the session's last-device target. Token-ownership checks also cover badge-only
  sends. Reordered requests are normalized to the token's latest badge revision.
- APNs can still delay or reorder requests already accepted by Apple, and
  offline read actions cannot update the server until activity is reported.
  A subsequent push/foreground refresh reconciles the icon; badge-only delivery
  is not a guaranteed immediate cross-device read receipt.
- New unread tracking starts with newly eligible events after this update;
  existing chat history and previously sent notifications are not backfilled.
  Badge support requires deploying the Worker and installing the updated iOS
  client. iOS asks for `.badge` along with alert/sound permission. Existing users
  can use **Notifications → Update notification permissions**, or enable
  **Badges** in iOS Settings. Demo mode does not generate real push badges.
  iOS does not re-prompt for `.badge` once alerts were granted, so the
  Notifications page reads the real Badges switch and shows
  "App icon badge: Off in iOS Settings" instead of failing silently.
- The macOS desktop draws its own Dock badge locally (Settings →
  Notifications → Dock badge, on by default): the number of sidebar sessions
  waiting on input, errored, or finished with activity newer than the synced
  seen marker — so opening a session on the phone drops it from the Dock too.
  The count is derived locally (the sidebar's rule). The Worker applies the
  same session rule, so the counts differ only where the phone policy filters
  events out (short runs, muted projects, disabled categories, child results)
  or the desktop counts what phones are never told about (project-less chats
  other than a workspace's own). Needs you items count as their workspace's
  one chat, as the Dock counts that chat once.

Activity reports carry only the selected session and a monotonic client
sequence. No keys, coordinates or content are collected. Online headless
engines and ordinary registry presence are not routing signals.

## Server and account boundaries

- Authenticated `/registry/:org/notifications/{settings,activity,register,unregister}`
  routes select `reg1/<org>/<user>` from verified authentication, not a supplied
  user header. JSON bodies have a streaming 16 KiB limit.
- `Notifications` stores preferences, per-session targets, activity, recipients and a bounded durable
  outbox in RegistryRoom SQLite. It consumes session transitions based on the
  row's execution-owner `deviceId`, not the device that replicated the row;
  this preserves notifications for iOS-started remote runs. The latest target
  is selected again immediately before delivery. Baseline snapshots,
  unchanged replay and stale transitions are still ignored.
- The execution host also posts a signed-in, structured session event at each
  status transition. This is the authoritative bridge when chat2 transcript
  replication is ahead of the asynchronous sidebar mirror; the event is checked
  against the current chat's owning device and account RegistryRoom.
- Notification alarms share scheduling with daily registry backup/GC. A
  notification alarm must not continually postpone the backup deadline.
- Events are rechecked against current run/status, project/chat existence and
  preferences immediately before sending. Normal events expire after 10 minutes;
  unresolved input expires after eight hours. Retry uses bounded exponential
  backoff. One alarm processes at most two events and 16 recipients per event,
  plus at most 16 badge-only sends (48 recipient calls total).
- `PushDevice` is global per APNs token/environment. Installation IDs, monotonic
  epochs and random leases prevent old registrations and delayed logout requests
  from overriding a newer owner. Retired installation watermarks do not expire.
  Registration and delivery are serialized through the ownership check.
- Successful sends are deduplicated per event/device, with stable APNs collapse
  IDs. This is **not an exactly-once delivery guarantee**: a crash between Apple's
  acceptance and recording the receipt can cause a retry. APNs collapse IDs and
  the iOS seen-event cache reduce that window.
- Invalid APNs tokens disable the registration. Revocation and invalidation
  discard the raw token while retaining replay-prevention metadata.
- iOS stores registration/revocation capabilities in `ThisDeviceOnly` Keychain
  storage. An offline logout queues revocation, which can be retried without an
  old account's bearer/refresh token.
- `/notifications/revoke` is an unauthenticated **revocation-only capability**
  endpoint: exact opaque binding ID, scope, lease and newer epoch are required.
  It cannot register, read or send.
- Account/config generations guard in-flight HTTP work, registration responses
  and notification navigation. Invalidated auth configurations cannot persist a
  late refresh over a newly signed-in account.
- A tap can wait for cold-start authentication/sync, but only opens an actual
  chat in the matching current workspace and project. No URL from the payload
  is followed.
- On iOS a workspace notice (`workspaceId` set) opens that workspace, and only
  when the payload's `chatId` is its own chat. An item notice then opens the
  board page that settles it: `plan` the plan's page, `approval` the
  approval's, `review` the exchange's, `asking` the thread's Asking page
  (with its plan for a work thread), and `routine` the routine's page. A
  decided item still opens its page; an item no longer synced here (or not that
  workspace's), or an `itemKind` the build doesn't know, leaves the tap on the
  workspace's chat. A malformed `workspaceId` drops the payload; a malformed
  item only drops the item (`PushPayload.parse`,
  `WorkspaceData.notificationTarget`).

## Unified notification semantics (Phase 1)

Every producer and consumer (Engine, Edge Worker, Desktop UI and iOS) shares
one semantic taxonomy, wire contract, APNs copy table and settings gate,
implemented in Rust by `crates/proto/src/notifications.rs` and pinned by
`protocol/vectors/notification-semantics-v1.json`.

### Privacy boundary (Scheme A on APNs)

- **Allowed on Edge / APNs:**
  - `kind` (`"completed" | "failed" | "input"` — plus `"badge"` for badge-only pushes)
  - `eventKind` (closed enum of 22 semantic event kinds)
  - `sourceKind` (closed enum of 5 source kinds)
  - `itemKind` (`"plan" | "approval" | "review" | "asking" | "routine"`) and `itemId`
  - `projectName`: sanitized `spaces.name` (plain/non-sealed in E2E) **for project sessions only** (never for workspaces)
  - `SessionAsk` stand-in metadata on registry rows and host event reports: `requestId`, `askedAt`, `fromChatId`, `permission`, `tone` (pure IDs, timestamps and closed enums; `goal:` prefix on `requestId` identifies blocked goals without leaking text)
- **NEVER sent to Edge / APNs:** chat titles (`chats.title`), workspace names
  (`bots.name`), prompts, tool commands/arguments, `SessionAsk.askedBy`,
  `SessionAsk.goal` (`objective`, `reason`), plan/routine titles or prompts,
  and model output.
- **Full decrypted context** is shown only locally where plaintext already
  lives: Desktop system banners and iOS foreground in-app banners.
- **Phase 2 (iOS Notification Service Extension)** is explicitly out of scope
  in Phase 1.

### Semantic taxonomy

#### Source kinds (`sourceKind`)

| `sourceKind` | Meaning | Workspace? |
|---|---|---|
| `session` | Ordinary project coding session | No |
| `subagent` | Subagent child chat (its own outcome, or a subagent ask direct or mirrored via `fromChatId` in a session/topic) | Only if inside a workspace |
| `topic` | Workspace's own chat / open topic, workspace-level approval, or peer exchange review | Yes |
| `plan` | Workspace plan (`botWork`), plan work thread, plan-started session (or ask under it), or plan-linked approval | Yes |
| `routine` | Workspace routine or `once` reminder (`botRoutines`), routine thread / project routine session, or routine-linked approval | Yes |

#### Event kinds (`eventKind`) and exact APNs copy

##### Action required (`kind: "input"`)

| `eventKind` | Trigger | Short semantic label (`label`) |
|---|---|---|
| `permission_warning` | `SessionAsk` with `permission` present and `tone == "warning"` | `High-risk approval needed` |
| `permission_command` | `SessionAsk` with `permission == "escalate"` (neutral / unset tone) | `Command approval needed` |
| `permission_access` | `SessionAsk` with `permission == "access"` (neutral / unset tone) | `File access approval needed` |
| `permission_network` | `SessionAsk` with `permission == "network"` (neutral / unset tone) | `Network approval needed` |
| `permission_tool` | `SessionAsk` with `permission == "tool"` (neutral / unset tone) | `Tool approval needed` |
| `question` | Non-permission, non-goal `SessionAsk` (or legacy `awaitingInput` with no `asking` metadata) | `Question waiting` |
| `goal_blocked` | `SessionAsk` without `permission` where `requestId` starts with `"goal:"` or `goal` is present | `Goal blocked` |
| `plan_proposed` | Workspace `botWork` row proposed and undecided (`itemKind: "plan"`) | `Plan awaiting approval` |
| `bot_approval` | Workspace `botApprovals` row pending and undecided (`itemKind: "approval"`) | `Workspace approval needed` |
| `peer_review` | Workspace incoming `botExchanges` row awaiting review (`itemKind: "review"`) | `Peer reply ready for review` |

Ask-based event kinds (`permission_*`, `question`, `goal_blocked`) select their
APNs `body` from `(eventKind, sourceKind)`:

| Group | `session` | `subagent` | `topic` | `plan` | `routine` |
|---|---|---|---|---|---|
| `permission_*` | `A session is waiting for your approval.` | `A subagent is waiting for your approval.` | `A workspace topic is waiting for your approval.` | `A workspace plan is waiting for your approval.` | `A workspace routine is waiting for your approval.` |
| `question` | `A session has a question for you.` | `A subagent has a question for you.` | `A workspace topic has a question for you.` | `A workspace plan has a question for you.` | `A workspace routine has a question for you.` |
| `goal_blocked` | `A session goal needs your help to continue.` | `A subagent goal needs your help to continue.` | `A workspace goal needs your help to continue.` | `A plan goal needs your help to continue.` | `A routine goal needs your help to continue.` |

Workspace Needs-You record items use fixed bodies:

| `eventKind` | Default `sourceKind` | `itemKind` | APNs `body` |
|---|---|---|---|
| `plan_proposed` | `plan` | `plan` | `Open Cypher to review the proposed plan.` |
| `bot_approval` | `topic` (`plan` if `workId` set, `routine` if from routine thread) | `approval` | `Open Cypher to review the approval request.` |
| `peer_review` | `topic` | `review` | `Open Cypher to review the drafted peer reply.` |

##### Outcomes (`kind: "completed" | "failed"`)

| `eventKind` | `kind` | `sourceKind` | `itemKind` | Short semantic label (`label`) | APNs `body` |
|---|---|---|---|---|---|
| `session_completed` | `completed` | `session` | — | `Session finished` | `Open Cypher to view the session.` |
| `session_failed` | `failed` | `session` | — | `Session failed` | `Open Cypher to view the session.` |
| `subagent_completed` | `completed` | `subagent` | — | `Subagent finished` | `Open Cypher to view the subagent.` |
| `subagent_failed` | `failed` | `subagent` | — | `Subagent failed` | `Open Cypher to view the subagent.` |
| `topic_replied` | `completed` | `topic` | — | `Workspace replied` | `Open Cypher to view the workspace.` |
| `topic_failed` | `failed` | `topic` | — | `Workspace reply failed` | `Open Cypher to view the workspace.` |
| `plan_completed` | `completed` | `plan` | `plan` | `Plan completed` | `Open Cypher to view the plan.` |
| `plan_failed` | `failed` | `plan` | `plan` | `Plan failed` | `Open Cypher to view the plan.` |
| `plan_stopped` | `completed` | `plan` | `plan` | `Plan stopped` | `Open Cypher to view the plan.` |
| `reminder` | `completed` | `routine` | `routine` | `Reminder` | `Open Cypher to view your reminder.` |
| `routine_completed` | `completed` | `routine` | `routine` | `Routine finished` | `Open Cypher to view the routine.` |
| `routine_failed` | `failed` | `routine` | `routine` | `Routine failed` | `Open Cypher to view the routine.` |

##### Legacy fallback (when `eventKind` is absent)

| `kind` | Base title | Body (session) | Body (workspace) |
|---|---|---|---|
| `completed` | `Task completed` | `Open Cypher to view the session.` | `Open Cypher to view the workspace.` |
| `failed` | `Task failed` | `Open Cypher to view the session.` | `Open Cypher to view the workspace.` |
| `input` | `Your input is needed` | `Open Cypher to view the session.` | `Open Cypher to view the workspace.` |

### `projectName` sanitization & title formatting

1. **Workspace omission:** If the notice belongs to a workspace (`workspace == true`,
   `sourceKind ∈ {"topic", "plan", "routine"}`, or an inherently workspace
   `eventKind`), `projectName` is always omitted (`None` / absent on wire).
   `bots.name` is sealed in E2E and never appears on APNs.
2. **Whitespace flattening & control-char stripping** (exact Unicode order,
   identical across Rust, TypeScript and Swift):
   - Replace every Unicode `White_Space` scalar (`\t`, `\n`, `\x0B`, `\x0C`,
     `\r`, `' '`, `U+0085`, `U+00A0`, `U+1680`, `U+2000..=U+200A`, `U+2028`,
     `U+2029`, `U+202F`, `U+205F`, `U+3000`) with an ASCII space `' '`.
   - Drop every remaining Unicode `Cc` control character (`U+0000..=U+001F`,
     `U+007F..=U+009F`).
   - Collapse consecutive ASCII spaces into a single `' '` and trim leading and
     trailing spaces.
   - If empty after cleaning, omit (`None`).
3. **Length cap:** Cap at **64 Unicode scalar values**
   (`NOTIFICATION_PROJECT_NAME_MAX_CHARS = 64`). When longer than 64 scalars,
   take the first 63 scalars, trim any trailing spaces, and append `'…'`
   (`U+2026`).
4. **APNs title formatting:**
   - With sanitized `projectName`: `"{projectName} · {label}"` (separator is
     `" · "`, space + `U+00B7` + space; e.g. `cypher · High-risk approval needed`).
   - Without `projectName`: `"{label}"`.

### APNs wire payload (`version: 1`)

Alert payloads preserve `version: 1` and backward-compatible `kind` (`"completed" | "failed" | "input"`), adding optional Phase 1 fields to `cypher`:

```json
{
  "aps": {
    "alert": {
      "title": "cypher · High-risk approval needed",
      "body": "A session is waiting for your approval."
    },
    "sound": "default",
    "thread-id": "<collapse>",
    "badge": 2
  },
  "cypher": {
    "version": 1,
    "scope": "<64-hex>",
    "kind": "input",
    "eventKind": "permission_warning",
    "sourceKind": "session",
    "projectName": "cypher",
    "eventId": "<uuid>",
    "chatId": "<chat-id>",
    "projectId": "<space-id-or-bot-id>",
    "workspaceId": "<bot-id-when-workspace>",
    "itemKind": "plan | approval | review | asking | routine",
    "itemId": "<item-id>",
    "badgeCount": 2,
    "badgeRevision": 14
  }
}
```

- `eventKind`, `sourceKind`, `projectName`, `workspaceId`, `itemKind`/`itemId`,
  and `badgeCount`/`badgeRevision` are omitted when not applicable.
- Badge-only payloads remain unchanged (`kind: "badge"`, no `aps.alert`, no
  `eventKind`/`sourceKind`/`projectName`).
- Older iOS builds ignore unknown `cypher` keys (`eventKind`, `sourceKind`,
  `projectName`) and unknown `itemKind` (`"routine"`), falling back cleanly to
  opening the workspace chat.

### Settings & routine gating contract

`NotificationSettings` adds `standingRoutines: boolean` (default `false`;
optional on wire for backward compatibility with older clients, defaulting to
`false` when omitted):

```json
{
  "mode": "always",
  "completed": true,
  "failed": true,
  "input": true,
  "subagents": false,
  "standingRoutines": false,
  "mutedProjects": []
}
```

Gate evaluation order (independent of delivery-time expiry and foreground iOS
viewer suppression):

1. **Muted project/workspace:** If `mutedProjects` contains `projectId`
   (the space id or workspace bot id) → **drop (`muted`)**. Suppresses
   everything, including `reminder`.
2. **`once` reminder (`eventKind == "reminder"`):** → **allow**. Exempt from
   `SHORT_RUN_MS`, `completed` and `standingRoutines`; suppressed only by
   step 1.
3. **Category / opt-in toggle:**
   - Standing workspace routine completion (`eventKind == "routine_completed"`
     with `standingRoutine == true`, i.e. `topicChatId == null`): requires
     `standingRoutines == true`, else **drop (`standing_routines_disabled`)**.
   - All other events check their legacy category:
     - `kind == "input"` requires `settings.input`
     - `kind == "failed"` requires `settings.failed`
     - `kind == "completed"` (including topic-scoped `routine_completed`,
       `plan_completed`, `plan_stopped`, `topic_replied`, `session_completed`,
       `subagent_completed`) requires `settings.completed`
     - If disabled → **drop (`category_disabled`)**.
4. **Subagent outcomes:** If `(child || sourceKind == "subagent" || eventKind ∈ {"subagent_completed", "subagent_failed"})`
   and `kind != "input"`, requires `settings.subagents == true`, else **drop
   (`subagents_disabled`)**. Subagent asks (`kind == "input"`) are NOT gated by
   `subagents`.
5. **Short-run filter (`SHORT_RUN_MS = 30_000`):** If `kind == "completed"`
   (note `reminder` already returned in step 2) and `durationMs` is known and
   `< 30_000` → **drop (`short_run`)**. Failures, action-required notices,
   `reminder`, and runs with unknown duration are never dropped here.
6. Otherwise → **allow**.

Apple may already have accepted a notification when logout/muting occurs. Those
in-flight system alerts cannot be recalled reliably; their text stays generic,
and cross-account taps are rejected. APNs acceptance also does not prove device
receipt or presentation.

## APNs credentials

The provider key is an **APNs token-auth key** (not an App Store Connect API key) for the
App ID `ai.mvp-lab.cypher.ios`, team `999875MHT4`, authorized for every APNs environment in
use. Its PKCS#8 `.p8` contents live only in the `APNS_PRIVATE_KEY` Worker secret, set
through a private interactive or file workflow — never chat, command arguments, git or
logs. Keep outgoing request tracing off: the APNs URL contains the device token.

Debug builds use the `development` (sandbox) environment; Release and TestFlight builds use
`production`. What counts is the exported IPA's signed `aps-environment` entitlement, not
its Info.plist. Transport uses TLS; this is not end-to-end encryption.

## Tests

Local suites cover policy/validation, authenticated routing, APNs payload/retry
classification, real workerd SQLite outbox persistence, token ownership,
desktop activity sampling, iOS registration/permission boundaries, in-app
suppression, cold-start scope checks, and auth-refresh invalidation.

```sh
cd apps/edge
npm run typecheck
npm run test:unit
npm run test:workerd
npm run build                 # deploy --dry-run only
```

For iOS Keychain tests, use **local ad-hoc signing** on the simulator:

```sh
export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
xcodebuild -project apps/ios/Cypher.xcodeproj -scheme Cypher \
  -destination 'platform=iOS Simulator,id=<isolated-dev-simulator>' \
  -parallel-testing-enabled NO \
  CODE_SIGNING_ALLOWED=YES CODE_SIGN_IDENTITY=- test
```

`CODE_SIGNING_ALLOWED=NO` produces an unsigned test host whose real Keychain
writes fail with `errSecMissingEntitlement (-34018)`. Do not skip the Keychain
tests or mistake that environment failure for an auth race.
