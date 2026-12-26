# Work v2: Unified Topic–Work Hierarchy, Delegate Mode, Auto-Routing, Context Anchor & Live Steer

Status: **Step 1 (contracts, design, shared vectors, tool registration) built; Step 2 (engine), Step 3 (desktop) and Step 4 (iOS) follow on this contract.**

Work v2 redesigns the Workspace Work system end to end on top of [Agent bots](agent-bots.md) and [Workspace topics](workspace-segments.md). It unifies the **Topic → Work** parent–child model, introduces lightweight single-session **Delegate** execution alongside **Direct** and **Orchestrate**, defines a balanced automatic routing policy with runtime mid-turn escalation hints, anchors background briefs to the originating Topic entry (`contextEntryId`), and adds E2E-safe live **Steer** (`SteerBotWork`) directly into running Work.

---

## 1. Goals and product decisions

1. **Keep Topic + Work naming.** Users continue to work with **Topics** (open/archived conversations inside a Workspace) and **Work** (background execution items spawned from a Topic). We do not rename them to Task/Run.
2. **Strict Topic → Work hierarchy.** Every `BotWork` row belongs to its originating Topic (`BotWork.chatId`). A **Plan** is not a separate entity; it is simply Work's awaiting-approval state (`WorkState::Proposed` with `decision == None`).
3. **Zero-friction single-session delegation.** When the owner has clearly directed implementation in a Topic and the workspace's default permission level (`Bot.plans.level`) is sufficient, single-session background work (`WorkKind::Delegate`, tool `delegate_work`) auto-dispatches immediately **without** an Approve card interruption, under a bounded default time limit (`Bot.plans.time_limit_minutes().min(60)` unless explicitly overridden within the workspace limit) and in an isolated git worktree by default (`worktree: true`).
4. **Explicit Plan Card approval where risk or coordination demands it.** Multi-step orchestrations (`WorkKind::Orchestrate`, tool `propose_plan`), cross-project or cross-device coordination, per-step model selection, unapproved/ambiguous designs, or any permission elevation above `Bot.plans.level` still require an explicit Plan Card approval (with verbatim `level_quote` verification for elevation).
5. **Balanced automatic routing.** Read-only investigation always happens first via `Direct` in the Topic. Before the first mutating edit or heavy build/test, small targeted local edits stay `Direct`, heavy single-repo work auto-dispatches `Delegate`, and multi-step/cross-device/ambiguous/elevated tasks propose `Orchestrate`.
6. **Anchored context, not hand-copied transcripts.** Background work records `contextEntryId` on `BotWork` so the host builds a bounded anchored brief from the originating Topic's messages up to that entry, eliminating brittle manual copying of long conversations into prompts.
7. **E2E-safe live steer.** Owners can steer running `Delegate` or `Orchestrate` Work from its Work detail page or card through `SteerBotWork`. Steer prose travels exclusively over the E2E-encrypted `SessionCommandPayload::Steer` channel on `BotWork::steer_target_chat_id()`, never in plaintext on `BotWork` registry rows.

---

## 2. Unified Topic–Work identity and hierarchy

### 2.1 Parent–child model

```text
Workspace (Bot)
├── Active Topics (upper zone, up to 5 open topics)
│   └── Topic (BotSegment + chat doc, `chatId`)
│       ├── Direct turns (inline in the Topic chat)
│       ├── Work child row (`BotWork`, `work.chatId == topic.chatId`)
│       │   ├── kind = "delegate"    → 1 step, 1 worker session, no orchestration thread
│       │   └── kind = "orchestrate" → 1..10 steps, orchestration thread (`threadChatId`), N worker sessions
│       └── Topic-scoped Routine (`BotRoutine`, `topicChatId == topic.chatId`)
└── Workspace Base (lower zone)
    ├── Aggregated Needs you (with originating Topic context & colour dot)
    ├── Standing Routines (`topicChatId == None`)
    └── History
        ├── Topics tab (each Topic shows its spawned Work deliverables directly)
        └── All Work tab (global cross-topic Work filter, each row showing its parent Topic context)
```

- **Shallow 2-level sidebar spine.** Active Topics show only live or finished-unread Work (`AwaitingInput`, `Running`, `Waiting`, `Unread`) and live topic-scoped Routines directly beneath their parent Topic (`topic_spine_children` in `crates/proto/src/parallel_topics.rs`). Once a finished Work item is read (`lastSeenAt >= finished_at()`), it collapses off the spine and stays attached to its originating Topic in History and in the global "All Work" view.
- **Plan as Work state.** There is no separate Plan model. Proposed `Orchestrate` work is `WorkState::Proposed` (`decision: None`), renders an inline Plan Card in its originating Topic, and appears in the Topic spine and Workspace Base Needs you until approved or cancelled.
- **Topic-grouped Work history and global All Work.** Shared pure projections in `crates/proto/src/parallel_topics.rs` — `topic_works`, `topic_work_groups`, and `all_work_entries`, pinned by `protocol/vectors/work-v2-v1.json` — guarantee identical grouping, search filtering, parent Topic resolution, and ordering on Desktop and iOS:
  - `topic_works(works, bot_id, topic_chat_id)`: non-cancelled Work deliverables belonging to one Topic, ordered by `activity_at()` descending then `id` ascending.
  - `topic_work_groups(works, segments, bot_id, query, include_cancelled)`: groups matching Work deliverables under their originating Topic (`TopicWorkGroup` carrying `topicChatId`, `segmentId`, `topicTitle`, `topicColourIndex`, `topicOpen`, `workIds`, `latestWorkAt`), ordered by `latestWorkAt` descending, open Topics ahead of closed on ties, then `topicChatId` ascending.
  - `all_work_entries(works, segments, bot_id, query, include_cancelled)`: flat global "All Work" list (`WorkHistoryEntry` carrying `workId`, `kind`, `state`, parent Topic context, and `activityAt`), ordered by `activityAt` descending then `workId` ascending.
- **Single-task-aware display formatting.** `BotWork` helpers (`progress_badge`, `step_count_label`, `card_subtitle`, `phase_summary`, `running_step_summary`) omit redundant single-step copy ("1 step", "Step 1 of 1", "0/1") for `WorkKind::Delegate` while preserving step counts and progress ratios (`2/4`, `3 steps`, `Step 2 of 4 · …`) for `WorkKind::Orchestrate`.

---

## 3. Execution modes: Direct, Delegate, Orchestrate

| Dimension | `Direct` | `Delegate` (`WorkKind::Delegate`) | `Orchestrate` (`WorkKind::Orchestrate`) |
|---|---|---|---|
| Entry point | Inline tools in the Topic (`bash`, `read`, `write`, `edit`, …) | `delegate_work` (`exposure: "model-only"`) | `propose_plan` (`exposure: "model-only"`) |
| `BotWork` row | None | Created immediately as `Running` (`kind: "delegate"`) | Created as `Proposed` (`kind` omitted = `"orchestrate"`) |
| Approval gate | Standard per-tool permission control in Topic | **Auto-dispatches immediately** (no Approve card) within workspace guardrails | **Always requires Approve card** (`Mutate resolveBotPlan`) |
| Orchestration thread | None | None (`threadChatId: None`) | Hidden owner thread (`threadChatId: Some(...)`) |
| Worker sessions | None (Topic itself) | Single worker session (`steps[0].sessions[0]`) | 1..10 steps, up to `Bot.plans.sessions_max()` sessions |
| Worktree default | Shared checkout (auto-worktree only on sibling Topic write lease conflict) | Isolated git worktree by default (`worktree: true`, opt-out with `worktree: false`) | Per-step choice (`create_worktree` / `start_session.worktree`) |
| Permission level | Topic `Work directly` rules | Strictly `<= Bot.plans.level()` (elevation refused; must use `propose_plan`) | Workspace default, or elevated with verbatim `level_quote` + owner approval |
| Time limit | Single Topic turn | Default `Bot.plans.time_limit_minutes().min(60)`; optional override within workspace limit | Default `Bot.plans.time_limit_minutes()` (default 4h, 15m–72h) |
| Context handoff | Full Topic transcript | Bounded anchored brief up to `contextEntryId` + `prompt` | Bounded anchored brief up to `contextEntryId` + plan steps |
| Live steer target | Topic composer directly | Worker session (`steps[0].sessions[0]`) via `SteerBotWork` | Orchestration thread (`threadChatId`) via `SteerBotWork` |
| Completion surface | Inline assistant reply | Result Notice card + short follow-up turn in originating Topic | Result Notice card + short follow-up turn in originating Topic |

### 3.1 Delegate auto-dispatch guardrails

`delegate_work` auto-dispatches without an Approve card **only** when every invariant holds:

1. **Capabilities & pause state.** The workspace has `capabilities.coordinate == true`, is not `paused`, and the named `project` resolves to a single space inside `Bot.scope`.
2. **Clear owner direction.** The Topic's prompt guidance restricts `delegate_work` to tasks the owner has clearly asked to implement, fix, build, or run. Exploratory, ambiguous, or unapproved architectural designs use `propose_plan` (or ask the owner first).
3. **No permission elevation.** `delegate_work` accepts no `level` or `level_quote` parameter. It always runs at the workspace default (`Bot.plans.level()`, which defaults to `workspace-write`). Any request requiring `danger-full-access` above a `workspace-write` workspace default must use `propose_plan` with verbatim `level_quote` and owner approval.
4. **Taint rule preserved.** If the originating Topic thread is tainted (e.g., after reading an external peer workspace answer via `ask_bot`, see [Agent bots §4.3](agent-bots.md#43-the-taint-rule)), `delegate_work` still requires explicit owner approval before starting a worker session.
5. **Bounded time and concurrency.** Default time limit is `Bot.plans.time_limit_minutes().min(60)` (clamped to `PLAN_TIME_LIMIT_MIN_MINUTES..=PLAN_TIME_LIMIT_MAX_MINUTES`). Explicit `time_limit_minutes` on `delegate_work` cannot exceed the workspace's configured `Bot.plans.time_limit_minutes()`. Running `Delegate` items count toward `Bot.plans.running_max()`; if all slots are full, the item waits in queue or reports the active limit consistently with `Orchestrate`.
6. **Single-project boundary.** `delegate_work` targets exactly one project (`project` required) and launches one worker session (`steps.len() == 1`). Multi-project or multi-step dependency chains must use `propose_plan`.

---

## 4. Balanced automatic routing matrix

Routing happens in two phases so the Workspace agent stays fast on small questions and never silently hijacks long or risky work:

| Phase / Situation | Mode | Rationale |
|---|---|---|
| **Any read-only investigation** (reading files, `grep`/`find`, `git status`/`log`/`diff`, `list_sessions`, `read_session`, diagnosing an error) | **`Direct`** | Always investigate first in the Topic before choosing an execution mode. Fast, zero startup overhead, keeps full visibility. |
| **Small targeted local edits** (approx. ≤ 5 files, quick verification, or git/PR/release housekeeping such as committing, opening a PR, tagging) | **`Direct`** | Faster than spinning up a worktree and worker session; keeps tight conversational feedback loops. |
| **Heavy single-repo implementation or verification** (> ~5 files / large diff, full workspace builds, test suites, simulator runs expected to take > ~3–5 min, isolated feature/fix worktree) | **`Delegate`** (`delegate_work`) | Auto-dispatches immediately into an isolated worktree + worker session while keeping the Topic free for parallel conversation. |
| **Multi-step parallel or dependent DAGs** (e.g., change project A then test project B, parallel review + implementation tracks) | **`Orchestrate`** (`propose_plan`) | Needs an orchestration thread to sequence steps, pass worktree/branch refs, and coordinate multiple sessions. |
| **Cross-project or remote-device work** | **`Orchestrate`** (`propose_plan`) | Requires explicit step-by-step visibility across projects/devices before launching remote runs. |
| **Per-step model/thinking choices** | **`Orchestrate`** (`propose_plan`) | `propose_plan` carries `coordinator` and per-step `session` overrides for owner review. |
| **Unapproved or ambiguous design** | **`Orchestrate`** (`propose_plan`) | Owner reviews the approach and steps on the Plan Card before any code is mutated. |
| **Permission elevation above `Bot.plans.level()`** | **`Orchestrate`** (`propose_plan`) | Requires verbatim `level_quote` verification and explicit Approve card confirmation. |

---

## 5. Runtime signals and mid-turn escalation hint

Static prompt rules alone are not enough when a task that looked small during investigation turns out to be large mid-turn. During a `Direct` turn in a Topic (`Role::Main`), the engine tracks lightweight per-turn runtime signals on direct tool calls:

- **Distinct mutated files** touched via `write` / `edit` (or mutating shell commands).
- **Cumulative direct execution duration** across mutating edits and build/test commands in the turn.
- **Heavy command detection** (long-running build, full test suite, or simulator commands crossing the ~3–5 min threshold or high file-edit fanout).
- **Checkout contention** when a sibling open Topic already holds a write lease on the same local checkout.

When the turn crosses the balanced threshold (for example, exceeding ~5 distinct mutated files or heavy/prolonged build-test execution while `capabilities.coordinate` is enabled and no Work has been dispatched yet), the engine appends a **non-blocking escalation hint** to the direct tool's result metadata/footer telling the model:

- The work is outgrowing inline `Direct` execution.
- Prefer finishing any clean checkpoint and handing remaining heavy implementation/verification to `delegate_work` (single-repo) or `propose_plan` (multi-step / design decision), rather than continuing to block the Topic turn.

The hint never hard-blocks an in-progress edit (avoiding half-written files); it nudges the model to transition cleanly at the next tool boundary.

---

## 6. Topic context anchoring (`contextEntryId`)

Previously, `propose_plan` carried only `BotWork.instruction` (the owner's newest message) plus whatever the Topic agent manually re-typed into `steps[*].detail`. Long discussions with constraints, rejected options, and investigation findings were easily lost or duplicated.

Work v2 anchors every `BotWork` row to its exact point in the originating Topic:

1. **Recording the anchor.** When `delegate_work` or `propose_plan` executes in Topic `chat_id`, the host records `BotWork.contextEntryId` (`Option<String>`) as the latest settled/in-flight transcript entry id in `chat_id` at that moment.
2. **Building the anchored brief (Step 2).** When launching the `Delegate` worker session or `Orchestrate` thread, the host reads the Topic doc up to `contextEntryId` and assembles a bounded context digest:
   - Recent owner messages and assistant investigation conclusions up to `contextEntryId` (bounded by character budget, newest turns prioritized, skipping engine-generated result-notice event wrappers and verbose raw tool outputs).
   - Active workspace decisions (`botDecisions`) recorded in the Topic.
   - Workspace `MEMORY.md` (already part of the workspace brief).
   - The explicit `prompt` (`Delegate`) or approved `steps` (`Orchestrate`) on top.
3. **E2E classification.** `contextEntryId` is strictly an opaque entry identifier (like `chatId` and `toolCallId`), carrying zero user prose. It is classified as a `plain` field on `botWork` in `crates/e2e/src/fields.rs`, `apps/ios/Cypher/Sync/E2EFields.swift`, and `protocol/vectors/e2e-rows-v1.json`. The anchored prose itself is assembled only on the host (which already holds the workspace E2E key) and written strictly into the E2E-encrypted worker/orchestration session doc.

---

## 7. E2E-safe live Steer (`SteerBotWork`)

Owners frequently want to redirect running Work ("skip the iOS simulator check, just run unit tests", "also update the migration doc") without hunting down an underlying hidden thread or worker session.

### 7.1 Wire contract

- **RPC method:** `SteerBotWork` (`cypher_rpc::methods::STEER_BOT_WORK`), unary, **forwardable** (routed to the workspace's host device via `targetDeviceId`), and classified **`chat_content: true`** (refused over non-Noise plaintext relay links when encrypted chats exist, per [E2E chats §10.3](e2e-chats.md)). Never exposed on `AgentRpc` (owner-only).
- **Request (`SteerBotWorkRequest`):**
  ```json
  {
    "workId": "w_...",
    "prompt": "Also add a regression test for empty steps.",
    "messageId": "msg_optional_dedup_id"
  }
  ```
- **Reply (`SteerBotWorkReply`):**
  ```json
  {
    "workId": "w_...",
    "targetChatId": "chat_...",
    "commandId": "cmd_..."
  }
  ```

### 7.2 Target resolution (`BotWork::steer_target_chat_id()`)

| `BotWork.kind` | `steer_target_chat_id()` | Behaviour |
|---|---|---|
| `WorkKind::Delegate` | `steps.first().and_then(\|s\| s.sessions.first())` | Steers the single worker session directly. |
| `WorkKind::Orchestrate` | `thread_chat_id.as_deref()` | Steers the orchestration thread, which coordinates its steps and workers. |

If `work.state != WorkState::Running` or `steer_target_chat_id()` returns `None` (e.g., the worker session or orchestration thread has not been created yet), `SteerBotWork` refuses cleanly with an actionable error.

### 7.3 E2E privacy invariant

> **Steer prose MUST NEVER be written to `BotWork` registry rows (neither plain nor sealed).**

Instead, the host handles `SteerBotWork` by queueing a durable `SessionCommandPayload::Steer { prompt, message_id, agent_prompt: None }` on `target_chat_id`'s `SessionDoc` via `DocHost::queue_command` (the exact same E2E-encrypted durable command channel used by `QueueCommand` for ordinary chats). This guarantees:

- Steer messages inherit the target session's per-chat E2E encryption key automatically.
- Steer messages appear cleanly in the worker/thread transcript and survive brief disconnects/restarts via the durable command ledger.
- Registry rows stay compact (under `WORK_ROW_MAX`) and never expose owner instructions to non-Noise sync paths.

---

## 8. Schema, RPC, E2E, and tool contracts (Step 1)

### 8.1 `BotWork` additive wire fields (`crates/proto/src/bot_records.rs`)

```json
{
  "id": "w1",
  "botId": "b1",
  "kind": "delegate",
  "contextEntryId": "entry-42",
  "worktree": true,
  "title": "Fix auth tests",
  "chatId": "topic-1",
  "state": "running",
  "steps": [{ "id": "1", "title": "Fix auth tests", "project": "sp1", "state": "running", "sessions": ["sess-1"] }],
  "createdAt": 1764400000000
}
```

- `kind`: `WorkKind` (`"orchestrate"` default, omitted on serialize via `skip_serializing_if = "WorkKind::is_orchestrate"`; `"delegate"` emitted for delegated work).
- `contextEntryId`: `Option<String>` (`skip_serializing_if = "Option::is_none"`).
- `worktree`: `Option<bool>` (`skip_serializing_if = "Option::is_none"`).
- All three are host-written (not in `BotWork::OWNER_FIELDS`).
- All three are classified as `plain` metadata in `botWork`'s E2E field table (`crates/e2e/src/fields.rs`, `apps/ios/Cypher/Sync/E2EFields.swift`, `protocol/vectors/e2e-rows-v1.json`).

### 8.2 Bot tool contract (`delegate_work` & `propose_plan`)

- `BOT_WORK_TOOLS` in `crates/proto/src/bot.rs` includes `"delegate_work"` (13 tools total). Orchestration threads (`Role::Work(_)`) exclude `"propose_plan"`, `"delegate_work"`, and `"stop_work"`.
- `BotToolKind::DelegateWork` in `crates/proto/src/view/tool_chips.rs` (and Swift `BotToolKind.delegateWork`) maps `"delegate_work"` to label `"Delegated work"`, icon `"play"`, group `"delegate-work"`, detail `"<title> in <project>"`, and kept fields `title`, `project`, `summary`, `worktree` (`protocol/vectors/tool-display-v1.json`).
- `crates/harness/src/pi/bot-tools.ts` registers `delegate_work` with `exposure: "model-only"` (so it draws an inline card in the transcript and stays out of `codemode` scripts) and schema:
  - Required: `title` (≤ 120 chars), `project`, `prompt` (≤ 30,000 chars)
  - Optional: `summary` (≤ 400 chars), `worktree` (boolean, default `true`), `session` (`model`, `thinking`, `fast`), `time_limit_minutes` (15–4,320, bounded by workspace limit)
- Claude (`pi-runtime/claude-driver/runtime.ts` → `pi-runtime/tools/sdk.ts`) and Antigravity (`pi-runtime/agy-driver/runtime.ts` → `mcp-http.ts`) dynamically load `BOT_TOOL_DESCRIPTORS` from `bot-tools.ts`, so `delegate_work` is automatically exposed over both MCP servers and excluded from `codemode` scripts via `exposure === "model-only"`.

### 8.3 Shared cross-client vectors (`protocol/vectors/work-v2-v1.json`)

Pinned by Rust tests in `crates/proto/tests/work_v2_vectors.rs` (and mirrored by iOS in Step 4):

1. `wireCompat`: legacy `BotWork` JSON decode defaulting `kind` to `Orchestrate`, re-serialization omitting `kind`/`contextEntryId`/`worktree` when default/absent, and `Delegate` round-trip emitting `"kind": "delegate"`, `"contextEntryId"`, `"worktree"`.
2. `steerTarget`: `steer_target_chat_id()` across `Delegate` and `Orchestrate` (populated, empty steps, empty sessions, blank ids, missing `threadChatId`).
3. `spineProjection`: `topic_spine_children` for mixed `Delegate` + `Orchestrate` rows under originating Topics (running, asking worker session, unread finished, read finished collapsing off spine, proposed plan awaiting approval).
4. `displayLabels`: single-task-aware `progress_badge`, `step_count_label`, `card_subtitle`, `phase_summary`, and `running_step_summary` comparing `Delegate` vs `Orchestrate`.
5. `historyProjection`: `topic_works`, `topic_work_groups`, and `all_work_entries` attaching Work deliverables under originating Topics and preserving the global "All Work" view with parent Topic context and query filtering.

---

## 9. Backward compatibility

- **Legacy `BotWork` rows.** Existing rows without `kind`, `contextEntryId`, or `worktree` decode as `WorkKind::Orchestrate`, `None`, `None`, and re-serialize without any of the three keys.
- **Older clients reading `Delegate` rows.** Shipped clients ignore unknown JSON fields on `BotWork`. A `Delegate` row arrives with `state: "running"`, `steps: [{ id: "1", title, project, state: "running", sessions: [workerId] }]`, and `threadChatId: None`, so older clients still display it as running Work, link to its worker session, and render its Result Notice when it completes.
- **Older engines and `SteerBotWork`.** Calling `SteerBotWork` against an older engine returns `UnknownMethod("SteerBotWork")`; clients can fall back gracefully to opening the session directly when the host predates Work v2.
- **Plan bodies (`planBodies`).** Long `Delegate` prompts and results reuse the existing `PlanBody` / `PlanResult` mechanism ([Plan bodies](plan-body.md)) with zero schema changes to `SessionDoc`.
