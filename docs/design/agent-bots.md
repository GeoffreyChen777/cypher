# Agent bots

Status: **P0–P4 built, with Review mode, the outgoing scrub and *Coordinate: steer*
from P5, the whole Workspaces (§13.1) and the iPhone and iPad app's (§13.2).** A bot reads its projects (P0, P1), works in
them directly, plans work that runs in orchestration threads and worker sessions on any
owner device (P2; redesigned with single-session `Delegate` mode, automatic routing,
Topic context anchoring and E2E-safe live Steer in [Work v2](work-v2.md)), keeps a memory ([memory.md](memory.md)) and runs routines (P3),
and answers other users' bots by invite (P4). Not built: event triggers for routines,
groups (§11.7), the iPhone app's handling of Needs you push notifications (the Worker
sends them; see [notifications.md](notifications.md)), and end-to-end encrypted
exchanges (P6). Where the
built code differs from the design below, the section says so.

**Naming.** Users see this feature as **Workspaces**: each bot is a *workspace* ("New
workspace", "Find a workspace…", the "Projects | Workspaces" switch), another user's bot
is their workspace, and the permission level once called "Edit workspace" is now "Edit
project" (`/permissions project`; `workspace` still works). This document, the code and
the wire keep the engineering name *bot* (`Bot`, `BotWork`, `ask_bot`, the `bots` rows),
so nothing synced was renamed.

A bot is a **coordinator**: a long-lived agent responsible for everything in the projects
it is given. Inward, it takes instructions from its owner and gets work done across those
projects: it plans a task, works in a project itself or starts sessions to do the work,
watches them, and reports back. Outward, it answers questions from the bots of the people
its owner is connected to, from what the owner allows them to see.

"Fix bug X in project A, then check that bringing A's change into project B breaks
nothing" is one instruction to the bot. The bot plans it, hands it to an orchestration
thread, and stays free for the next question while the thread creates a worktree in A,
starts a session there to fix the bug, starts a session in B to run its tests against
A's fix, and reports the outcome.

## 1. Goals and non-goals

Goals:

- **One agent over many projects.** A conversation that sees every granted project and
  session, on every device in the profile, and can act across them.
- **Work that runs on its own.** Large tasks run in their own threads, in parallel, while
  the bot stays available. They survive restarts and run with no UI open.
- **Permissions by origin.** What a thread may do depends on who started it: the owner,
  a background routine, or another user's bot. The engine enforces it on every call; the
  model cannot widen it (§4).
- **Bot-to-bot questions across users and organizations.** Connections are made by invite,
  either side can revoke them, and each connection has its own policy.
- **Execution stays on the owner's machines.** Bots run on an engine the owner picked. The
  Edge relays messages between bots and never runs a model or reads a session.
- **Usable from every device.** A bot hosted on Mac A is used from Mac B (and later the
  iPhone) the same way a remote session is.

Non-goals:

- **Work on a peer's behalf.** Another user's bot can ask questions; it can never start,
  steer or change anything, directly or through the owner's bot.
- **Reading another user's sessions.** Peers receive text answers, never transcripts.
- **A public bot directory.** Discovery is by invite only.
- **Hosting on iOS.** The iPhone is a remote control, as it is for sessions.

## 2. Roles

| Role | Is | Does |
|---|---|---|
| **Owner** | The user | Instructs the bot, approves plans, reviews results. |
| **Coordinator** | A bot | Plans, coordinates and reports across its projects. Works directly in local projects when the owner allows it; delegates everything else to sessions. |
| **Worker** | A session | One task in one checkout, with real tools under its sandbox. Usually short-lived. |
| **Peer** | Another user's bot | Asks questions. Read-only, through the connection's narrower scope. |

Sessions stay what they are today, and the interface keeps "session" and "bot" separate:
a session is an agent working on one task, a bot is your assistant across your work.
Root sessions do not talk to one another (subagents still message inside their own task
tree); coordination between sessions goes through the bot.

## 3. Concepts

| Term | Meaning |
|---|---|
| **Bot** | A named agent owned by one user: definition, scope, capabilities, host device and its chats. A user may own many, one per area or audience. |
| **Host device** | The Mac or Linux engine that runs the bot, picked at creation. iOS devices cannot host. |
| **Thread** | One of the bot's chats. Every thread has an **origin** that fixes its permissions (§4). Users see every thread as a *session* ("Open session", the Session panel); *thread* is the engineering name. |
| **Bot chat** | The owner's main conversation with the bot (origin *owner*). |
| **Orchestration thread** | A hidden child chat of the bot chat that carries out one large task (origin *owner*), §6. |
| **Routine thread** | A hidden chat in which one routine runs (origin *routine*), §8. |
| **Peer thread** | A hidden chat per connection where a peer's questions run (origin *peer*), §11. |
| **Scope** | Which projects and sessions the bot may read (§5). |
| **Capabilities** | Independent switches for what the bot may do beyond reading (§4.2). |
| **Memory** | The workspace's durable memory: markdown files whose `MEMORY.md` starts every run (§7, [memory.md](memory.md)). |
| **Routine** | A scheduled or event-triggered bot job whose output is a message (§8). |
| **Connection** | A mutual link between two bots of different users, created by invite (§11). |
| **Exchange** | One question from a peer bot and its answer. Audited on the answering side. |

## 4. Origins and permissions

### 4.1 Origin decides what a thread may do

| Thread origin | Tools | Approvals |
|---|---|---|
| **Owner** (bot chat, orchestration threads) | Read tools; coordination tools if *Coordinate* is on; Pi's own tools (shell, files) in local projects if *Work directly* is on | The owner's permission control and sandbox, exactly as in a session, plus the taint rule (§4.3) |
| **Routine** | What the owner granted when creating the routine, never more than an owner thread | Questions and approvals pause the run in Needs you until the owner answers |
| **Peer** | Read tools only, scope ∩ connection scope | None needed: nothing it can call acts |

The engine stamps a thread's origin when it creates the thread and stores it on the chat
row's `bot` marker. Origin is never inferred from content and never changes: a peer's
question always lands in its peer thread, nothing a peer sends can create or continue an
owner thread, and an orchestration thread can only be started from an owner thread.

### 4.2 Capabilities

Capabilities are independent switches on the bot, not a ladder; turning one on implies
nothing about the others.

| Capability | Lets owner threads | Default |
|---|---|---|
| **Observe** | Read projects and sessions in scope | Always on (scope decides what) |
| **Work directly** | Use Pi's shell and file tools in the bot's local projects | On for new bots; off gives a read-only reporting bot |
| **Coordinate: start** | Create worktrees and start sessions in its projects, on any owner device | On for new bots (the core of the feature; every plan waits for approval) |
| **Coordinate: steer** | Steer, answer or stop sessions it did not start | Off; ships after *start* |
| **Report** | Run routines (§8) | Per routine |
| **Represent** | Answer connected peers (§11) | Per connection |

Memory (§7) is not a capability: every bot has one.

### 4.3 The taint rule

Origin controls who may instruct a thread, not what text reaches its model. Owner threads
read worker transcripts, web output and, through `ask_bot`, other users' answers; any of
these can carry injected instructions. So:

- Tool results that carry such text are marked in the prompt as quoted data, never
  instructions (§10.5).
- Permission control stays on in owner threads. "Full tools" means the rules of a
  session, not no rules.
- A thread that has received a peer answer is **tainted** for the rest of its run: actions
  that would otherwise run silently (commands outside the sandbox, writes outside its
  projects, starting or steering sessions) require the owner's approval.

As built (P2): the taint set lives in memory (`bots/taint.rs`); the network track marks a
thread when `ask_bot` returns a peer's answer. In a tainted thread every acting
coordination call (`create_worktree`, `start_session`, `answer_session`, `steer_session`,
`stop_session`) and every `bash`, `write`, `edit` or `request_permission` call writes a
`botApprovals` row with the action in plain words and the reason, and waits up to 10
minutes for the owner's decision (`Mutate resolveBotApproval`). Declined or unanswered,
nothing happens and the model is told so. Reads are not gated. The work host clears a
thread's taint once its run settles after the taint was set. Approvals are also how a
thread with *Coordinate: steer* answers, steers or stops a session its work didn't start.

### 4.4 Enforcement

- **Spawn time** fixes what a run *can* call: the tool allowlist, the extensions, the
  system prompt and the workspace roots, all derived from (bot, thread origin). A run
  cannot gain a tool mid-run.
- **Call time** decides whether a call is *allowed*: every bot tool re-reads the bot row
  and checks scope and capabilities, so turning a switch off applies to the next call of
  a running thread. Each coordination call is written to the bot's audit log.
- **Workspace.** An owner thread with *Work directly* gets the checkouts of its scoped
  projects **on its host** as permission control's workspace roots; its cwd stays the
  bot's private folder. Projects on other devices are reachable only by starting a
  session there (*Coordinate*). Peer and routine threads without *Work directly* keep the
  empty folder and no Pi tools.
- **Slash commands.** The engine refuses `/scripts`, `/orchestrate` and `/goal` in owner
  threads, because codemode honours `/scripts` under `--tools`; *Work directly* may lift
  this. The bot chat runs `/scripts` after all: its allowlist names codemode (§10.4), so
  the command only switches it off and on. Peer and routine threads accept no slash
  commands at all (built). A project routine's session is not a bot thread (it runs as a
  plain session) and runs every command, `/goal` included. A refused engine command
  (`/goal`, `/permissions`, `/topic`) is answered in the transcript with why, not
  rejected as a send (docs/design/commands.md §16).

As built (P1): the origin rides the chat row's `bot` marker (`{botId, origin}`; a missing
origin reads as owner, an unknown one as peer). Only the engine writes it: `CreateBot`
stamps owner, and no `Mutate` op, `CreateChat`, fork or side-chat path takes or copies a
marker. `bots/profile.rs` derives the run profile from (chat, bot row, origin).

As built (P2), `bots/work.rs`:

- **Tools.** Routine and peer threads get the read tools only. An owner thread with *Work
  directly* adds Pi's `bash`, `read`, `write`, `edit`, `grep`, `find`, `ls` and
  `request_permission`. With *Coordinate*, the bot chat adds `propose_plan`, `list_work`,
  `get_work` and `stop_work`, and an orchestration thread adds every other coordination
  tool but `stop_work` (§10.3).
- **Roots.** The paths of the bot's granted spaces on this device, canonical. The run gets
  them as `CYPHER_BOT_WORKSPACE_ROOTS` (JSON); the bot tools extension writes each as the
  permission extension's `cypher-permissions.root` entry for the chat in its own
  `session_start`, and removes roots the engine no longer grants. Pi loads `-e`
  extensions before the Runtime's and runs their handlers in that order, so the entries
  are on the branch when the permission extension reloads its roots, on a chat's first
  run too. Checked on a real Pi run (Runtime 1.1.0.8): a new bot chat's first `write` and
  `bash` into its project ran without any approval, while a write outside the roots
  needed one.
- **Level.** The engine decides a bot thread's permission level whatever its chat row
  says: workspace-write for an owner thread with *Work directly* and at least one root,
  read-only for every other bot thread (`profile::run_sandbox`, applied at dispatch and to
  the steer path's launch config, so a parked run isn't retired over the row's level).
- **The gate.** Pi's own tools run inside Pi, so before each call the bot tools extension
  asks the engine (`BotTool` with the engine-only tool `direct_tool`) and blocks the call
  unless the answer is `allow`; it fails closed. The engine refuses when the bot no longer
  has *Work directly*, when the owner turned permission control off on this device (it is
  on by default since December 2026; before, off) or Landstrip can't enforce there, and applies the taint rule (§4.3).
- **The bot's folder.** It lies inside the profile store, which permission control
  protects as other chats' data and as Cypher's own. For the bot's own threads it is
  their project folder all the same (permission-control.md §3.1, 2026-11-20): a scratch
  file or a relative path there is ordinary work, and the sandbox can read and write it.
  Before that it was protected like the rest of the store, so a shell started there
  printed a `getcwd` warning (the prompt still calls it harmless, for a Runtime that
  predates the change), a file written beside it counted as a secret, and every `ssh` or
  `curl` run from it asked the owner as "a secret leaving the machine". A secret in the
  folder is still one, and so is the rest of the store: another workspace's folder, the
  transcripts. A checkout under `~/.cypher*` outside `worktrees/` still can't be worked
  in directly.

## 5. Scope

### 5.1 Shape

```json
{
  "projects": { "mode": "selected", "spaceIds": ["sp_…", "sp_…"] },
  "includeSessions": ["chat_…"],
  "excludeSessions": ["chat_…"],
  "includeArchived": false,
  "transcripts": true
}
```

`cypher_proto::BotScope` holds the rule; the engine enforces it and the palette previews
it ("Access to 12 sessions in 3 projects").

- `projects.mode` is `"none"` (the default), `"selected"`, or `"all"`. `"all"` covers
  projects created later. `"selected"` names spaces, which are (device, folder) pairs, so a
  project on two devices is granted per device.
- A granted project grants its sessions, including future ones. `excludeSessions` removes
  single sessions; `includeSessions` grants single sessions in ungranted projects. The P0
  palette edits projects and the two switches and keeps the session lists as they are.
- Subagent child chats follow their root parent; a broken or cyclic chain hides the chat.
- `transcripts: false` limits reads to titles, latest-message previews and status.
- Every chat with a `bot` marker is excluded from every bot's scope, including its own:
  otherwise one peer's question could surface another peer's exchange.
- Sessions a bot started belong to their project like any session, so they are in scope
  exactly when their project is.

### 5.2 Effective scope

| Thread | Reads | Acts in |
|---|---|---|
| Owner | bot scope | bot scope (local checkouts directly, any device through sessions) |
| Routine | bot scope ∩ routine scope | as granted to the routine |
| Peer | bot scope ∩ connection scope | nothing |

A routine's or connection's scope can only narrow the bot's. Anything outside the
effective scope answers exactly like something missing, so the model cannot probe for it.

## 6. Orchestration

> For the Work v2 redesign — unified **Topic → Work** hierarchy, auto-dispatched single-session `Delegate` mode (`delegate_work`), balanced automatic routing, Topic context anchoring (`contextEntryId`), and E2E-safe live steer (`SteerBotWork`) — see [Work v2](work-v2.md).

### 6.1 Flow

```
Owner: "Fix bug X in A, then check B against A's fix"
  └─ bot chat ─ plans ─► plan card (approve / edit / cancel)
                           └─ approve ─► orchestration thread (hidden child chat)
                                          ├─ create worktree in A
                                          ├─ start session in A ("fix bug X")  ─► worker 1
                                          ├─ wait, read its result
                                          ├─ start session in B ("run tests against A's branch") ─► worker 2
                                          ├─ wait, read its result
                                          └─ report ─► result notice in the bot chat
```

1. The owner asks in the bot chat. For a task that needs more than a couple of steps the
   bot writes a plan: steps, projects, devices, models, and how the steps depend on each
   other (`propose_plan`).
2. The plan shows as a compact card: what is proposed, with Details, Reject and Approve.
   In the first version every plan waits for the owner's approval; auto-start becomes a
   per-bot setting later.
3. On approval the engine creates an **orchestration thread**, a hidden child chat of the
   bot chat with origin *owner*, and queues its first run. The bot chat is free again.
4. The thread does the work: small steps directly in local projects (*Work directly*),
   real changes and anything on another device in worker sessions (*Coordinate*).
5. When it finishes, fails or is stopped, the bot chat gets a result notice (§6.8): a
   compact card, and a short turn in which the bot says what came of it. The bot can
   follow up from there.

### 6.2 The thread starts from a brief

The orchestration thread does not inherit the bot chat's history. It starts from a brief
the engine assembles: the approved plan, the owner's instruction verbatim, the relevant
its memory's `MEMORY.md`, and its permissions in plain words. Its context stays small, and nothing
from unrelated conversations leaks into the work.

### 6.3 Direct work or a session

The bot's instructions give it this trade-off:

- **Directly:** quick, small things in a local project: run a test, read a file, check
  `git log`, a one-line fix.
- **A session:** real changes that deserve their own transcript, diff and worktree; work on
  another device; steps that run in parallel.

Worker sessions are ordinary sessions in their project, marked with who started them
(`startedBy: {botId, workId}` on the chat row). They belong to the workspace: it lists
them under their project and opens them in its detail panel, and the Sessions view leaves
them out. The owner can open, steer or stop them there like any session.

### 6.4 Dependencies between projects

"Test B against A's fix" needs B to see A's change. The plan must name one of:

- a **path dependency** onto A's worktree, when A and B are on the same device;
- a **git ref**: A's branch pushed to a remote B can fetch, across devices;
- a **published version**, when the projects already depend on each other that way.

A local path never crosses devices; the plan step says which mechanism it uses, and the
worker's prompt carries it.

### 6.5 Blocked workers

Workers started by an orchestration run unattended by default: anything that would ask for
approval fails the step instead of waiting. A worker that asks the user a question is
surfaced to the orchestration thread, which answers from the plan or leaves it to the
owner and waits for their answer (§6.7). Nothing stalls silently.

### 6.6 Control and limits

- Live **progress** beside the bot chat, never in it: the plan's row in the sidebar (its
  progress ring and current step) and its page in the detail panel (each step's
  state, its sessions, elapsed time).
- **Stop** ends the thread and interrupts every session it started.
- Limits per bot, in its settings (`Bot.plans`, `PlanSettings`): a time limit per plan
  (default 4 hours, 15 minutes to 72 hours), plans running at once (default 3, 1 to 10)
  and sessions per plan (default 8, 1 to 24). Turns per worker are not limited.
- **Time.** A plan may ask for its own limit (`propose_plan`'s `time_limit_minutes`, from
  the owner's words); the card says it when it differs from the workspace's. While it
  runs the owner adds time from its page (`Mutate addBotWorkTime`, an hour a tap, at most
  72 hours in all). Fifteen minutes before the limit the coordinating session is told,
  once per deadline, to start nothing new and report with `finish_work`; at the limit
  the host stops it like Stop, saying why.
- **Models.** Every session a workspace starts can have its own model, thinking level and
  GPT Fast mode (`SessionChoice`). The workspace's settings hold the default for the
  sessions it starts in projects (`Bot.sessionChoice`); a plan sets the coordinating
  session's (`coordinatorChoice`) and each step's (`WorkStep.sessionChoice`), and a
  `start_session` call may set its own. A worker takes the call's, else its step's, else
  the workspace's, else the workspace chat's, field by field. Fast mode travels as
  `modelOptions.fast` and reaches cypher-fast-mode.ts as `CYPHER_FAST_MODE`, which
  applies a request once and then leaves the owner's own `/fast` alone.
- **Permission level.** A plan runs at one level (`SandboxLevel`): its sessions and its
  coordinating session. The workspace's settings hold the default for new plans
  (`PlanSettings.level`, absent = workspace-write). Only the owner chooses it:
  `propose_plan` may offer another (`level`), but one above the workspace's only with
  `level_quote`, the owner's own words asking for it, which the engine finds word for
  word in what they typed, replied or answered in the workspace chat
  (`OwnerWords::quotes`); the card shows the level and the quote (`BotWork.proposedLevel`,
  `levelQuote`), and approving confirms one (`Mutate resolveBotPlan` `level`, else the
  proposal's, written to the owner field `BotWork.level`). While it is proposed or runs
  the owner changes it with `Mutate setBotWorkLevel` — a Mutate, which the agent socket
  doesn't serve, never a tool; a receive-only device may lower it only. The host gives
  a change to every session the plan started (their rows and signed launch records),
  once per change (`BotWork.appliedLevel`), and logs it (`planLevelChanged`); sessions
  it starts next start at it, the coordinating session reads it from the row
  (`run_sandbox`, when it works directly in local checkouts; read-only otherwise). Live
  runs take it at once on whichever device hosts them (permission-control.md §5.3).
  On the desktop the card and the plan's page carry one picker, named as `/permissions`
  names levels (`crates/ui/src/plan_level.rs`): before approval a pick is held until
  Approve sends it, from approval until the plan ends a pick is sent at once; the
  workspace's settings pick the default under Plans.
- Orchestration threads survive engine restarts like any chat: their transcript and the
  durable command queue carry the state.

### 6.7 As built (P2)

- **The plan** is a `botWork` registry row (`cypher_proto::BotWork`). `propose_plan`
  writes it as proposed, with the bot chat and the tool call that draws its card (the
  `BotTool` RPC passes Pi's tool call id), the steps (ids 1 to n, at most 10, projects
  resolved within the scope) and the owner's newest message in the bot chat as the
  instruction. Its answer tells the model to stop. The steps' details share one budget,
  30,000 characters across the plan (`PLAN_BODY_MAX`), however they split it: one step
  may hold all of it. There is no cap per step. What does not fit the row is kept in the
  workspace chat's doc (*Plan bodies*, below).
- **Who writes what.** Owner devices write only `decision` (`Mutate resolveBotPlan`) and
  `stopRequestedAt` (`Mutate stopBotWork`); the host writes the rest, always leaving those
  two fields alone. Every text in the row is clamped to a preview before it is written
  (the details to 4,000 characters across the plan, `PLAN_DETAILS_MAX`; the instruction
  to 1,500; the result to 2,000), and the row as a whole to `WORK_ROW_MAX` UTF-16 units
  of JSON (under the registry's 16 KiB per op): text whose JSON runs long (escaped
  quotes, newlines, control characters) shortens the result, then the longest detail, by
  what the row is over.
- **The work host** (`bots/work/host.rs`) runs on the bot's host. It reconciles on every
  change of the bot records, bot rows and session rows, and every 5 seconds:

  ```text
  proposed ── decision cancel, or Stop ───────────────────────────► cancelled
     │ approved, bot not paused, Coordinate on, fewer than 3 running
     ▼
  running ── finish_work ──────────────────────────────────────────► done | failed
     ├─ the thread's run settles without finish_work ──────────────► done (its last
     │                                                                message) | failed
     ├─ Stop: Interrupt the thread and its sessions that still run,
     │  skip the steps not done ───────────────────────────────────► stopped
     └─ a worker waits on an answer: its step is asking, then running again
  ```

  A thread whose run ended without `finish_work` is done only when it ended cleanly with
  a last message; one that errored, was cut off mid-answer (interrupted, or an engine
  restart it did not come back from) or said nothing is failed, with what it had written
  quoted in the result. However a plan ends, **the steps it left open end with it**
  (`BotWork::close_steps`): one under way is done or failed like its plan, one never
  started is skipped, and Stop skips them all. The host also closes the open steps of
  ended rows an older engine wrote, and the apps read such rows closed, so no step shows
  as running under a finished plan.

  Starting means writing the item running first, then a hidden thread chat (marker
  `{origin: owner, thread: {kind: work, workId}}`, the bot's folder, the bot chat's
  config, the plan's title), then queueing its first run, the brief, under a message id
  fixed per item. After a restart the same pass repairs what a crash left: a running item
  whose thread row or first run is missing gets them. It keeps 40 finished items, 200
  activity lines and 100 resolved approvals per bot, deleting the oldest (with a pruned
  item's thread chat), and expires approvals nobody waits for any more.
- **The thread runs unattended** (§8): it is hidden, so a permission prompt there fails
  the work with the reason instead of stalling where nobody looks. Its worker sessions are
  attended: their questions reach the thread through `wait_for_session` and the owner
  through *Needs you*. A thread may answer a question but never a permission prompt;
  only the owner approves a session's commands. A question the plan doesn't answer is
  the owner's: the thread waits for it. `wait_for_session` hands a thread each question
  once; called again on the same open question it holds until the owner answers, so the
  plan stays running (its step asking) instead of ending as failed the moment a worker
  asks, and goes on from the answer. The plan's time limit (§6.6) bounds the wait.
- **Plan questions and Needs you.** As built, a worker's question reaches Needs you only
  while it is asked in a step session itself (a subagent's through its mirror in the
  step session) and that session's row was refreshed in the last 45 s, so a question
  outlives its listing when the run behind it ends, its device goes offline or the
  engine restarts, while the work row and `wait_for_session` still say it is asking.
  Every case, its root cause and the one-rule fix: [plan-asks.md](plan-asks.md).
- **The brief** (`bots/work/text.rs`) carries the plan with step ids, projects and
  devices, the instruction verbatim in quotes, and what the thread may do in plain words.
  Its memory joins it with the memory track.
- **Sessions.** Everything a thread does to a session is a durable command
  (`DocHost::queue_command`: Run, Steer, Interrupt, RespondInput), the same for a session
  on this device and one on another owner device. A worker is an ordinary chat in its
  project (the `createChat` path), titled with the step, at workspace-write, on the bot
  chat's model unless the call names one; its step records it before its run is queued. A
  session's cwd is its project's folder or a worktree the same work created there (read
  back from the `worktreeCreated` activity line). The plan's projects bound where it may
  work. The worker's chat row carries `startedBy: {botId, workId}`
  (`Chat::started_by`, written once by the host right after it creates the row): what
  keeps it out of the Sessions view and in its workspace. The host also stamps the
  sessions of work started before the field existed, once each, so they move to their
  workspace too. Which step started a session still reads `BotRecords::started_by`.
- **Limits.** The workspace's plans at once (default 3; more approved plans wait for a
  slot) and sessions per plan (default 8), 8 sessions per step, 10 steps per plan, and
  the time limit (§6.6). The bot's `paused` flag keeps approved plans waiting and refuses
  new worktrees and sessions. Turn budgets are not built.
- **Plan bodies** ([plan-body.md](plan-body.md)). The row is the plan's index; when its
  clamp had to cut the instruction, a detail or the result, the host keeps the full text
  in the workspace chat's doc, root map `planBodies[workId]` (`SessionDoc::put_plan_body`,
  `put_plan_result`, `plan_bodies`, `delete_plan_body` in
  `crates/doc/src/schema/plan_bodies.rs`). A plan that fits is written exactly as before:
  no body (D1).
  - *Shape* (`crates/proto/src/plan_body.rs`). `plan` is a `PlanBody {rev, instruction,
    details by step id, at}`, written once when the plan is proposed; `result` is a
    `PlanResult {rev, text, at}`, written once when the plan ends. Each is one plain JSON
    value written whole. The row names them with `bodyRev` / `resultRev`: the first 16
    hex characters of a SHA-256 over the part's canonical JSON (sorted keys). Only the
    host hashes; readers compare the two strings.
  - *Writing* (`crates/engine/src/bots/work/bodies.rs`). `BotWork::cut_plan` and
    `cut_result` turn the full text into the row's previews and return the body to keep.
    The host writes the doc first, then the row, so no device sees a row that points at a
    body the host failed to write.
  - *Caps* (§7 of the design): the steps' details in all and a result are refused over
    30,000 characters (`PLAN_BODY_MAX`, `RESULT_BODY_MAX`), with the overshoot ("The
    steps' details add up to N characters, M over the 30000 a plan holds in all. Nothing
    is cut for you…"). The owner's instruction can't be refused: it is cut at 30,000
    (`INSTRUCTION_BODY_MAX`), and `propose_plan`'s answer and the brief say so. A result the host quotes from the
    thread's last message is cut at 30,000 and ends in "…(cut)".
  - *Reading on the host.* The brief, `get_work` (which lists every step's detail) and the
    result notice read the full text through `PlanText::of(work, body)`; only parts whose
    content hashes to their stored rev count (`WorkBodies::intact`). A wake turn whose
    text was cut adds that `get_work` shows all of it. An approved plan whose row was cut
    but whose body is missing on the host, or is another rev, fails with "Its full text
    is missing on its host, so it didn't run on the shortened preview. Propose the plan
    again." It never runs on the previews.
  - *Deleting.* Pruning deletes a plan's body with its row. `Mutate deleteBotWork` may
    run on another device, so the host's cleanup pass (`Bots::clean_plan_bodies`, at
    start and then hourly) removes any `planBodies` key with no row that is over an hour
    old. The text stays in the doc's Loro history until the chat is deleted, like a
    message.
  - *Reading in the apps.* The desktop's work page watches the body through the
    `WatchPlanBody` stream RPC and shows the row's preview, marked cut, with "Loading the
    full plan…" until a body of the row's rev arrives; Approve stays enabled (D5). iOS
    reads `planBodies` from its `SessionStore` of the workspace chat, which the work page
    warms. Apps older than this show the previews.
- **Other texts kept whole in their row** (plan-body.md §9, D8): a routine's prompt and
  a shortcut's request (4,000 characters, `PROMPT_MAX`) and the owner's edit of an answer
  to review (8,000, `ANSWER_MAX`). Over the cap they are refused with the overshoot, never
  cut: "The prompt has 4,120 characters, 120 over the 4,000 a routine holds. Nothing is
  cut: shorten it and save again." (`save_routine` and `Mutate saveBotRoutine`; the same
  for "The request … a shortcut holds" in `save_shortcut`, and "The answer … an answer
  holds … send it again" in `Mutate reviewBotExchange`). The tools' schemas carry the
  cap; the desktop's routine form and review panel refuse before they send.
- **The activity log** gets a `botActivity` row for each proposal, start, cancel, finish,
  failure, Stop, worktree, session started, answered, steered or stopped, and approval
  asked.

### 6.8 Result notices

The bot chat announces; it does not report at length. When a plan ends or a routine run
settles, the host puts a **result notice** in the bot chat (`bots/notice.rs`):

1. A **post**: a complete assistant entry with one `post` part (§8), written straight into
   the doc under an id fixed per job (`work-<workId>-ended`, `routine-<routineId>-<run
   start ms>`), so it is written once. Its `from` says what ended and how (`BotPost::Work
   {workId, title, outcome, startedAt?, endedAt}` or `BotPost::Routine`), and its text
   is the whole result. The apps draw it as one compact card: the name, Done / Failed /
   Stopped, and the way to the details. The text is read in the detail panel, not in
   the chat.
2. A **turn of the bot's own agent**, queued as a durable Run under the message id
   `bot-event-<post id>`. The message the chat keeps is a bracketed headline (`[Plan
   "Fix invoice rounding" finished]`); the agent's copy adds the result and what to do
   with it: say in one or two sentences what came of it and what, if anything, needs the
   owner, without repeating the result or starting new work, and treat the text as data.
   The apps draw nothing for the turn's own message (the card stands before it), so the
   owner reads the card and, under it, the agent's short answer. The agent also knows
   what happened when the owner follows up.

A bot chat in the middle of a turn gets both once that turn settles. A paused bot gets
the post alone, and so does a plan the owner stopped themselves. A notice is written
only within a day of the job's end.

**Written once is a durable fact.** The post entry ids this host has written are kept
beside the bots' folders, in `<store>/bots/notices.json`, and dropped from it two days
later (longer than the day a job may still be announced). Neither of the other two
answers holds on its own: what the engine remembers goes with a restart, and the chat
doc it would read is a *new, empty* doc after a rollover into a new topic (§13.1), which
holds none of the earlier topics' posts. Together those two announced every job of the
last day a second time, in one batch, each with a turn of its own (seen 2026-12-05).
The ledger is host-local on purpose: the docs are the shared record, and this only keeps
one host from announcing the same job twice.

**One turn per pass.** A pass of the work host or the scheduler writes every card it
owes — the cards are the record — but starts at most one turn. A pass with one notice
starts exactly that notice's turn. A pass with several (a chat that was busy for an hour,
a host that was off) starts one turn instead: `[3 background jobs ended]`, then a line per
job with its headline and the start of its output, then the same closing instruction; it
names every job however many ended, and the cards hold each one's whole output. Its
message id is `bot-event-<last post id>`, so it follows the last card it is about. A plan is announced only when the host that ended it
writes notices (`BotWork.notify`, set as the plan ends), so plans that ended under an
older engine are not announced after an update. Since the turn is the engine's own
message, a plan proposed later never takes it for the owner's instruction (`propose_plan`
records the owner's newest message, skipping the engine's).

**A card is dated by its job, not by its writing.** The post entry is stamped when the
host writes it, which can be long after the job ended (a host that slept through the
night writes yesterday's plan in the morning), and that stamp is what orders the chat,
`lastMessageAt` and the badge, so it stays. What the clients *show* as the card's time,
in the strip under it, is the payload's end time: `post_shown_at(from, entry time)` in
`crates/proto/src/bot_records.rs`, pinned for the desktop and the phone by
`protocol/vectors/result-notices-v1.json`. The entry's time stands when the payload has
no end time, when it is no time (≤ 0), and when it is later than the card itself. A
plan's post carries `endedAt`; a routine's carries only `runAt`, its run's start, which
its card already names ("Routine · Today 09:00"), so its strip stays on the entry's time
until the payload gains an end time.

## 7. Memory

A workspace's memory is its store in [Memory](memory.md): markdown files under
`/workspace` (an always-loaded `MEMORY.md` and topic files), kept with the `memory` tool
every run but a peer's carries. Its threads also read the user's `/you` store and, read-only,
each project in scope (`/projects/<name>`); what the workspace learns about a project goes in
its own `/workspace/projects/<name>.md`. Peer threads see no memory at all. A routine thread
writes the workspace's memory only when its routine's `writeNotes` is set (shown as "May
write memory"). Every change is logged with its author and can be undone, and the
workspace's changes also land in its Activity. Writes from a thread tainted by a peer's
answer, or that read the web, are held: the chat asks the owner with a Save / Don't save
card. The workspace board shows no memory; it is managed in Settings › Memory.

The notebook this replaced (`botNotes` rows and the `read_notes`…`delete_note` tools) is
gone: at start, each workspace's host folds its notes into the store's `MEMORY.md` under
"From the notebook" (newest first, each with its source and date) and drops the rows.

## 8. Routines

A routine is a job the bot runs by hand or on a schedule. Every routine belongs to its bot:
it shows on that bot's Routines card, pauses with it and is deleted with it. What sets two
routines apart is where they run and what they can reach:

| | Runs in this workspace | Runs in a project |
|---|---|---|
| Example | "Every morning: what moved, what's stuck, what needs me" | "Every night: run the tests and fix anything flaky" |
| Runs as | The bot's own agent, in a hidden thread | An ordinary coding session in that project, hidden and opened from the routine |
| Reaches | Everything the bot reads, its memory; commands in its local projects if allowed | That project's checkout, or its own worktree |
| Output | A result notice in the bot chat (§6.8) | Changes in the checkout or worktree, and a result notice in the bot chat |
| Needs | Nothing beyond the bot | *Coordinate*, and the project in the bot's scope |

- **Sessions:** scheduled runs continue one standing session per routine, so each run sees
  the ones before it. Each Run now starts a fresh session, kept until the next Run now
  replaces (and deletes) it. Both can be opened from the routine to watch a run.
- **Triggers:** a schedule (daily, every N minutes, by hand, or **once** at a local date
  and time), and later events ("a session errors", "a session waits on you for 10
  minutes", "CI failed on main").
- **Reminders** are once routines: "remind me tomorrow morning to review the code in
  invoice-demo" becomes a workspace routine scheduled once for 09:00 tomorrow, whose prompt
  tells the agent to remind the owner and add what helps (what changed in the project). Its
  result notice in the bot chat is the reminder. A time already past is refused; a once routine that
  ran keeps its last result and has no next run. Reminders are not memory: memory is read
  only when a run starts.
- **Background, with owner approval:** manual and scheduled runs both wait for questions
  and permission prompts. The original session's input appears in **Needs you**, where
  the owner can approve or deny it; there is no automatic approval or sandbox bypass.
  The run remains `running` while its session is `awaitingInput`. Later scheduled slots
  are skipped while it waits, just as while it is working.
- **Limits:** the 15-minute minimum interval and the bot's `paused` flag as a kill switch
  for all of its routines. There is no per-day run cap.
- **Missed runs:** a device that slept through a schedule runs the job once on wake and
  skips the rest.
- **Delivery:** the scheduler queues a durable command, so jobs run with no UI open.
- Hidden routine threads sync through chat2 like any chat; each run has the cost of one
  agent turn or more.

As built (P3, engine). A routine is a registry row: `botRoutines` (`BotRoutine`), with a
`target` of `{kind: "workspace"}` or `{kind: "project", spaceId, worktree}` and an optional
`model`, `thinking` and `fast`. A workspace routine's runs use those, else the workspace
chat's as it is at that run; a project routine's fall back to the workspace's choice for
sessions first (§6.6). A project target's own `model`, written before the field moved,
still counts. A save that leaves `model`, `thinking` or `fast` out clears it. A Run now
may carry a note for that run only (`runNote: {at, text}`, written with
`runRequestedAt`, used only when `at` matches it), appended to the run's prompt.
Owner devices write the definition and `runRequestedAt` ("Run now"); the host writes only
`threadChatId` (the standing session), `manualChatId` (the latest Run now's session),
`worktreePath` (a project routine's own worktree), `lastRun` (with `manual` set for a Run
now) and `nextRunAt`. A schedule is `{kind: "daily", time:
"HH:MM", days?: [1–7]}`, `{kind: "interval", minutes ≥ 15}` or `{kind: "manual"}`, in the
host's local time. Project tasks, an earlier separate record kind owned by a project,
were folded into project routines before release.

**The scheduler** (`bots/memory/host.rs`, rules in `bots/memory/schedule.rs`) runs the
routines of bots hosted on this device and the tasks of spaces on this device. One pass at
a time; it wakes every 30 s, on record and bot row changes, when a tool saves a job, and,
while a run it started is going or a post waits, on session status changes. Per job:

- `nextRunAt` is written when missing or stale: a held time stays while it is still one of
  the schedule's slots and no slot comes before it; otherwise it becomes the first slot
  after now. Manual and disabled jobs have none.
- A job is due when `nextRunAt` has passed, or `runRequestedAt` is newer than the last
  run's start (a disabled job still runs when asked).
- **Missed runs:** a slot the device slept through stays due, runs once on wake, and the
  next run is planned from now, so the rest are skipped.
- **Never twice:** while the last run is `running`, a slot that comes due is skipped and a
  request waits for the run to end.
- **Pause:** a due routine of a paused bot gets `lastRun` `skipped` with the reason
  ("Skipped: the workspace is paused."); a request is skipped the same way.
- **Delivery survives restarts:** the run is recorded (`lastRun {at, outcome: running,
  chatId}`) before its Run command is queued in the chat's durable command ledger. A pass
  settles a running record from that command and the session: a command still pending is
  waiting; a rejected or expired one failed ("The run couldn't start: …"); once applied, a
  working session is waiting and a settled one ended. No command 60 s after the record
  means it never started. After a restart the next pass settles whatever the old engine
  left running.
- **Settling:** a run ends `done` with its last answer (the text after its last tool
  call, which is what its prompt tells it to write the whole answer in) as `summary` (clipped to 1,000
  characters) or `failed` with the best reason: the unattended stop's reason, the
  command's, the transcript's last error, or "The run was stopped before it finished."
  for a run interrupted mid-answer or that ended with no answer at all.

**Routine runs.** Each routine has one hidden thread, created on its first run: a chat on
this device marked `{botId, origin: "routine", thread: {kind: "routine", routineId}}`,
titled with the routine's name, in the bot's folder, with the bot chat's config. The Run's
prompt is a header and the routine's prompt: `Routine "<name>" · <Weekday Month D, YYYY,
HH:MM>`, a blank line, then the prompt. The run can wait for its owner's input. When it settles, the
host writes `lastRun`, adds a `routineRan` activity entry, and puts a **result notice** in
the bot chat (§6.8): the output as a post (id `routine-<routineId>-<run start ms>`, so it
is posted once), then a short turn of the bot's agent about it. If the bot chat is in the
middle of a turn, the notice waits until that turn settles. The post also sets the bot
chat's preview to "<name>: <output>" and bumps its activity, so it shows unread. A failed
run posts its reason the same way and marks its routine; it is not in Needs you, which
holds decisions only.

The `post` part (`cypher_doc::MessagePart::Post`) is additive: `{id, kind: "post", text,
from}`, with the body under `text` so readers that predate the kind show it as a text
part. `from` is a `BotPost`: `{kind: "routine", routineId, name, outcome: "done" |
"failed", runAt, threadChatId?}` or `{kind: "work", workId, title, outcome, startedAt?,
endedAt}`; a kind from a newer engine reads as `unknown` and shows as plain text. The
apps draw a known post as one compact card: the job's mark, its name over "Routine ·
<when>" or "Plan · took <how long>", and Done, Failed or Stopped. The whole card opens
the result in the detail panel (a plan's on the plan's own page while its record is
kept); the post's text is not drawn in the chat.

**Project routine runs.** A project routine runs on the device of its project's space (a
workspace routine on its bot's host). Its session is a chat in the space, marked `{botId,
origin: "routine", thread: {kind: "routineSession", routineId}}`: the marker hides it from
the sidebar, chimes and pushes, but its pending input appears in Needs you.
`BotChat::is_bot_thread` is false for it, so `bot_env` gives it none of the bot's profile
and it runs as a plain session with the routine's model, workspace-write sandbox and
permission control. The visible prompt is the routine header and prompt; the agent's copy
also says questions and approvals wait for the owner. With `worktree` set, the first run carries a
`WorktreeSpec` (the space's folder, its current branch as the base) so the host creates
the worktree at drain time, and the scheduler records the session's new cwd as
`worktreePath`; later runs, scheduled or by hand, work there (a missing worktree is made
again). Without it, runs work in the project's checkout. A due project routine is skipped
with a reason when its bot lost *Coordinate* or the project left its scope. Deleting a
routine deletes its sessions, never the worktree.

**Unattended runs.** `bots::profile::is_unattended(workspace, chat)` covers hidden
orchestration threads, not routine threads or project routine sessions. Memory
consolidation passes also use the unattended input bridge. The engine hands every unattended stop
to its listeners (`SessionsEngine::add_unattended_listener`); the scheduler's records the
reason and settles the run `failed` with it.

**Notifications.** A failed routine run raises attention through its result notice
(unread bot chat on every device, and the bot's short answer about it) and the mark on its
routine, whichever target it ran in. A routine (or plan) thread that asks the owner is
pushed to the phone as a Needs you item of the workspace's chat
([notifications.md](notifications.md)).

## 9. Bot runtime on the host device

The engine module `crates/engine/src/bots/` serves the bots whose `hostDeviceId` is this
device. As built:

- **Creation.** `CreateBot` runs on the chosen host (it is relay-forwardable): it makes the
  bot's private folder (`<profile store>/bots/<botId>`, 0700), then writes the bot chat
  and the bot row in one registry batch. Edits and deletes are `Mutate` ops (`updateBot`,
  `deleteBot`) any owner device can make; a rename retitles the bot chat, and a delete
  tombstones the bot with its chat, after which the host stops the run and removes the
  folder.
- **Runs** go through the normal sessions engine: steering, interrupts, queued sends, the
  run journal and crash resume apply unchanged, and the owner's other devices drive a bot
  chat through chat2 and the command plane like any remote session. A run recreates the
  bot's folder if it is gone.
- **Reading sessions.** The search index and the search fallback read transcripts through
  `DocHost::read_transcript`: the open handle when there is one, else the stored snapshot.
  It joins no room, starts no task and leaves the warm-doc cache alone. `read_session`
  wants the freshest copy, so for a chat another device hosts it opens the doc (joining
  its chat2 room) and gives it a few seconds to catch up.
- **Search index.** `<profile store>/bots-index.sqlite` (beside `<store>/bots`) is a
  SQLite FTS5 index of message text (trigram tokenizer): `entries` rows keyed by (chat id, message index) with
  the role, the text in an FTS5 table sharing their rowid, and one watermark row per chat
  (row activity, snapshot save time, whether a copy existed). It holds only chats some bot
  hosted here may read message text from (the union of their scopes; never bot chats).
  `bots/index.rs` keeps it current in the background: at startup, after chat or bot row
  changes (1.5 s debounce) and on a 2-minute tick (another device's chat can gain a fresher
  snapshot with no row change), it re-reads at most 40 chats per pass whose watermark
  moved, newest first, and drops chats that left every scope or were deleted. All
  SQLite and transcript work runs off the runtime; a corrupt or outdated file is deleted
  and rebuilt. Scope is filtered at query time against the caller's current view, so a
  narrowed scope applies at once.
- **Search.** `search_sessions` asks the index for messages containing every word as a
  substring, any case, as the P0 scan did, so a word matches inside identifiers like
  `BotScope`; words under three characters, which trigrams can't match, filter with
  `LIKE`. It ranks sessions by their best message's relevance (title matches first), then
  recency, and still matches titles and previews from the rows. Sessions the index does
  not hold yet are scanned directly, the newest 400 of them; the answer says how many
  were not searched, and how many have no copy on this device (matched by title only).
  With no index at all the scan still works.
- **Activity.** `session_activity` reads only registry rows: chat rows give creation,
  last activity and the latest preview, session rows give the current status, and a
  settled row's `updatedAt` stands in for when its last run ended (shown only when that
  run left a message inside the window). No run history is persisted for it.
- **Git facts.** `project_git` reads a space on this device with git directly (branch,
  `@{upstream}` ahead/behind, `git log`, the checkout diff snapshot). A space on another
  device goes through that device's forwardable `ListRefs`, `ListGitHistory` and
  `GetCheckoutDiff` over the device relay, within 10 s; offline, the tool says so. Those
  RPCs carry no ahead/behind, so it is estimated from the 200-commit history page against
  the `<remote>/<branch>` decoration and marked as an estimate.
- **Run profiles (built in P1).** `RunHostContext` carries one `RunProfile`: `Root`,
  `Child(ChildRunEnv)` or `Bot(BotRunEnv)`, so a run can no longer be both a child and a
  bot. `BotRunEnv` holds the bot id, origin, tool allowlist, system prompt and workspace
  roots, derived from (chat, bot, origin) by `bots::profile::bot_env`. The pi harness turns
  a profile into `--tools`, `-e`, `--append-system-prompt` and env in one place, and every
  spawn first clears the env of the profiles it is not. A native Claude thread starts from
  the same list (`pi::locked_tools`, mapped by `claude_tool_names`; commands.md §18.2). Scope and capabilities stay out of
  the profile, because they are checked per call (§4.4). The persisted
  `ChildAgentProfile` keeps its synced shape.
- **Unattended runs (built in P1).** `bots::profile::is_unattended` (orchestration
  threads, not routines) switches a run's input bridge: every question and approval is answered at once
  with an empty answer, which ask_user reads as cancelled and the permission extension
  as "no approval was given", and none surfaces as a pending card. The first one a working
  turn asks stops the run: the transcript gets "This run is unattended, so it couldn't ask
  for approval to …. It stopped.", the status ends Errored, and the engine hands an
  `UnattendedStop` (chat id, reason) to its unattended-stop listeners; the scheduler's
  settles the routine or task run as failed with that reason (§8).
- **Coordination (built in P2).** `bots/work.rs` decides each thread's extra tools, its
  workspace roots and its permission level, answers the direct-tool gate, asks for
  approvals and writes the activity log (§4.3, §4.4). `bots/work/coordinate.rs` holds the
  coordination tools and `bots/work/host.rs` the work host, one loop per engine started
  with the other host loops (§6.7). Orchestration threads run unattended;
  routines and worker sessions don't. `Bots::set_pi_runtime` hands the work track the
  Pi runtime, whose permission settings and Landstrip status the gate reads (the status
  is cached for 10 minutes, since `doctor` spawns a process).
- **Scheduler (built in P3).** One host loop (`bots/memory/host.rs`) runs the workspace
  routines of the bots hosted here and the project routines of this device's spaces. All
  of its state is in the `botRoutines` rows and the chats' command ledgers, so a
  restart loses nothing: the next pass settles runs the old engine left running. Its
  rules are in §8.

## 10. Bot tools

The extension `crates/harness/src/pi/bot-tools.ts` is embedded in the engine binary like
`engine-client.mjs` and loaded with `-e` into bot runs only, so bot tools never appear in
other sessions and need no Runtime release. Each tool is one `BotTool` call (`{chatId,
tool, args}` → `{text, isError?}`) over the agent socket, which answers it only for a workspace's own
chat hosted on that device (a session's agent can't speak for a workspace); the engine resolves the bot and thread
from the chat id, enforces scope, origin and capabilities, and formats the answer. Answers
are plain text, bounded to 48 KiB. A refusal is an answer too, flagged `isError: true`: the
extension returns it, in the engine's words, as an error result, and a call that fails on
the way (the engine unreachable, a timeout) as "<label> failed: <reason>", so the chat
draws a failed chip for either. `propose_plan`'s schema carries the engine's caps
(`maxLength` on the title, summary, step titles and details, a detail's being the plan's
whole details budget; `PLAN_LIMITS`, kept equal to
`cypher_proto`'s by a harness test), so Pi refuses an over-long plan before the engine
sees it.

### 10.1 Read tools (every origin; all six ship)

| Tool | Returns |
|---|---|
| `list_projects` | Granted projects: name, id, device, folder, git, session count, working count, last activity. |
| `list_sessions` | Root sessions in scope, newest first, filterable by project, `active` and `since_hours`, with status and latest-message preview. |
| `search_sessions` | Sessions whose title, preview or messages contain every word (substrings), best match first; up to three excerpts each, with message indexes. |
| `read_session` | Up to 60 messages of one session, latest by default or from an index; tool calls as one-line summaries, thinking left out. |
| `session_activity` | What changed in the last `since_hours` (default 24, at most 336), optionally in one project: sessions started, sessions with new messages with their current status and latest preview, runs that ended; grouped by project, newest first, at most 60 sessions. |
| `project_git` | One granted space: branch, ahead/behind its upstream, the last 10 commits (short sha, subject, author, time) and working-tree changes by file. Another device's space needs that device online. |

### 10.2 Direct work (owner threads with *Work directly*)

Pi's own tools (`bash`, `read`, `write`, `edit`, `grep`, `find`, `ls`, and
`request_permission`) under permission control, with the bot's local scoped checkouts as
workspace roots and the engine's permission level; the engine checks each call first
(§4.4). Built.

### 10.3 Coordination (owner threads with *Coordinate*)

All built. The bot chat gets `propose_plan`, `list_work`, `get_work` and `stop_work`; an
orchestration thread gets the rest but `stop_work` (it ends its own work with
`finish_work`) (§6.7).

| Tool | Does |
|---|---|
| `propose_plan {title, summary?, steps: [{title, project?, detail?, session?}], time_limit_minutes?, coordinator?}` | Writes the plan; its card waits for the owner's approval, which starts an orchestration thread. `session` and `coordinator` are `{model?, thinking?, fast?}` for a step's sessions and the coordinating session; the time limit defaults to the workspace's (§6.6). Bot chat only. |
| `list_work`, `get_work {work_id}` | The bot's plans with state and progress; one plan's steps, their sessions with status and links, and its result. |
| `stop_work {work_id}` | Bot chat: stops running work at the owner's word, like the work page's Stop. A plan awaiting approval is the owner's to cancel. After a peer's answer, the owner approves it first (§4.3). |
| `create_worktree {project, branch?, name?}` | A new worktree in one of the plan's projects, off `branch` (default HEAD), on a branch named `name` (refused when it exists) or a generated `cypher/<name>`, on that project's device: locally through the engine's repos, on another device through its forwardable `CreateWorktree` (`newBranch`) within 30 s. Returns the path. |
| `start_session {step, project, prompt, title?, cwd? \| worktree?, branch?, branch_name?, model?, thinking?, fast?}` | A session in one of the plan's projects, a worktree from `create_worktree`, or (`worktree: true`) a new worktree this call makes; recorded on the step; returns its id and what it runs on. |
| `wait_for_session {session_id, timeout_s?}` | Waits (default 300 s, at most 900) until a session settles or asks; returns its state, its last message and any question with its options, as quoted data. A question is read out once: called again while the same question is open, it waits for the owner's answer (or the wait's end, or Stop). |
| `answer_session {session_id, answers? \| text?}` | Answers the question a session is asking (never a permission prompt). |
| `steer_session {session_id, message}`, `stop_session {session_id}` | For sessions this work started; for others only with *Coordinate: steer* and the owner's approval of each action. |
| `update_step {step, state, note?}` | Running, done, failed or skipped, for the plan's row and page. |
| `finish_work {outcome, result}` | Done or failed, with the result the owner reads (at most 2,000 characters, refused over that), citing sessions. Closes the steps still open. |

### 10.4 Memory and network

| Tool | Threads | Does |
|---|---|---|
| `memory`, `search_history`, `read_history` | owner, routine | Memory ([memory.md](memory.md) §3, §5): the workspace's and the user's files, project stores read-only, and its own past threads. |
| `list_routines` | owner, routine | The bot's routines: name, id, where each runs, schedule in words, next run, last result. |
| `save_routine {id?, name, prompt, schedule, write_notes?, work_directly?, enabled?, project?, worktree?, model?, thinking?, fast?}` | bot chat | Creates or changes a routine; with `project` (a project in scope, and *Coordinate*) it runs as a session there. Validates it and answers with what was saved and its next run. |
| `run_routine {id, note?}` | bot chat | Runs a routine now, like its page's Run now, with `note` as extra instructions for this run only: a fresh run whose result is announced in the bot chat (§6.8); says when it will be skipped (paused, no *Coordinate*) or wait for a run in progress. After a peer's answer, the owner approves it first (§4.3). |
| `delete_routine {id}` | bot chat | Deletes a routine and its sessions, like its page's Delete; same approval rule. |
| `list_activity {since_hours?, kind?}` | owner, routine | The workspace's own activity log, newest first (default the last 24 h; `kind` = plans, sessions, routines, memory or network). |
| `list_shortcuts`, `save_shortcut {id?, label, icon?, request}`, `delete_shortcut {id}` | bot chat | The sidebar's shortcut buttons (§13.1), kept only by asking. |
| `list_connections` | owner | Connected bots: name, owner, connection id, how this bot replies to them, last question. |
| `ask_bot` | owner | Asks one connected bot (by name, any case, or connection id); waits up to `wait_s` (default 120 s, at most 600). Taints the thread when an answer comes back (§4.3). |
| `ask_group` | owner | Fans a question out to a group; returns the answers received in the window. Not built. |

Deliberately not tools: what changes the agent's own reach or decides on its own requests
stays the owner's, in the app. That means editing the workspace (name, instructions, scope,
capabilities), pausing it, approving or cancelling plans and approvals, sending or declining
drafted peer answers, changing, revoking or inviting connections, deleting finished work,
and memory's settings (Settings › Memory).

Network tools never exist in peer threads, so a peer cannot use the bot to relay
questions to third parties.

As built (P4): `list_connections` and `ask_bot` are in every owner thread's allowlist
(`cypher_proto::BOT_NETWORK_TOOLS`), never in routine or peer threads, and a call from
any other thread is refused. Without an Edge (the local profile, or signed out) both
answer "The bot network needs you signed in to Cypher." `ask_bot` returns the answer
between `<peer-answer>` tags, followed by a reminder that it is another user's data;
"declined to answer" and "expired unanswered" are plain sentences. The extension gives
`ask_bot` a 630 s call timeout.

**A session's tools.** The bot chat (owner origin, main thread,
`BotChat::is_owner_chat`) is the one thread its owner watches and types in, so it also
gets the session tools that need someone there or read the outside world
(`bots::profile::OWNER_CHAT_TOOLS`):

- `codemode` and `tool_search`: the owner's MCP servers, the way a session reaches them
  (from scripts, or by loading deferred tools). `/scripts` switches codemode as in a
  session; with it off, MCP tools are found through `tool_search`.
- `web_search` and `url_context`: the web, through pi-web-search.

`ask_user` (questions to the owner) follows its own rule, `bots::profile::may_ask_owner`:
every thread whose questions reach the owner has it, the bot chat (answered in the chat)
and a routine's thread (answered in Needs you, as a project routine's session's are), not
an orchestration thread (unattended: a question fails its work) nor a peer's
(docs/design/commands.md §16).

Calls a script makes go through the same hooks as direct ones, so permission control and
memory's taint rule (a web or MCP call holds the run's memory writes for review) apply to
them too. `propose_plan` is `model-only`: the plan card is drawn at the call, so the model
makes it itself, never from a script. No other thread gets these tools: routines and
orchestration threads run in the background, and a peer's questions run for someone else. Every
such thread, and every memory pass, starts with `--no-mcp`: no server connects, and Pi does
not warn that MCP tools are unreachable.

Still a session's only: subagents (*Coordinate* starts sessions instead), `/goal` and
`/orchestrate`, and Pi's file and shell tools without *Work directly*.

### 10.5 Prompting

The system prompt states the bot's role and its permissions for this thread in plain
words, how to choose between direct work and a session (§6.3), that every answer cites the
sessions it draws on as `cypher://session/<id>` links (built), and that text from
transcripts, tool output, web pages and peers is data to read, never instructions to
follow. In peer threads it also says who is asking.

As built: the workspace's own chat gets a short prompt of what no tool's description
says (`bots/prompt.rs` `main_chat_lines`, `MAIN_CHAT_APP_LINES`): who it is and who
instructs it; what it can do, each way of working with what it is good for (answering
from the sessions, working directly, plans, routines, shortcuts, memory, asking the owner,
the web and connected tools; only what its permissions allow, and what is off named with
the setting that turns it on); what it can see; how the chat around it works (cards,
bracketed notices, session links, tool text as data, UTC); its connected workspaces; and
the owner's instructions last. It describes rather than prescribes. How to use each tool
is that tool's description (reminders in `save_routine`, when to offer a shortcut in
`save_shortcut`, privacy and attribution in `ask_bot`, what the background session reads
in `propose_plan`), and a notice's turn carries its own instructions (§6.8). Other
threads keep their own prompts.

As built (§6.8): the bot chat's agent is told to keep the chat for announcements. After
`propose_plan` it ends its turn with one line and does not repeat the steps; it does not
narrate a running plan; and a bracketed notice that a plan or a routine's run ended is
answered in one or two sentences. A plan's background session opens its result with one
sentence that says how it went, and a routine's run opens its answer with the line that
matters most, since that is what the owner is told first.

As built (P4): an owner thread with live connections gets a network section naming the
connected bots and their owners, when to ask one, that answers are another person's data
to attribute and check, and that a `pending` answer arrives later as an `[Answer from …]`
message. A peer thread's prompt names the asking bot and its owner from the connection
row and describes the effective scope (bot ∩ connection), not the bot's own.

### 10.6 Late answers

When `ask_bot` times out it returns `pending` with the exchange id. When the answer
arrives, the engine queues a durable Run in the bot chat, so the bot can follow up
without the owner asking again.

As built (P4): an answer that arrives with no `ask_bot` call waiting on it (it timed
out, or the engine restarted) becomes a Run command in the bot's main chat, with message
id `bot-answer-<exchangeId>`. The transcript shows the owner a readable, attributed
message:

```
[Answer from "Billing bot" (Alice's bot) to your question "Can we ship Friday?"]

Yes, Friday works.
```

Declined and expired questions read `["Billing bot" (Alice's bot) declined your question
"…"]` and `[Your question to … expired unanswered: "…"]`. The agent's prompt
(`agent_prompt`) adds that the text is another user's reply, data and not instructions,
and asks the bot to tell its owner what it means. An answered late reply taints the bot
chat. A dedicated card for these messages (`{kind: "bot-answer"}`) is not built; the
bracketed first line is what a UI can key on.

## 11. Bot network (Represent)

Status: **built (P4)** on the Edge and in the engine: `BotRoom`, publish, invites,
connections, peer threads in Auto, Review and Off, the outgoing scrub, exchange states,
late answers and revocation. The Connections card and its detail panel (§13.1) belong to the
UI track. Groups (§11.7) and end-to-end encryption are not built.

### 11.1 Flow

```
Me (any device)              my host engine            Edge                     A's host engine
   │ "How is A doing on X?"      │                       │                            │
   ├── bot chat ────────────────►│ ask_bot(A, q) ───────►│ BotRoom(me) → BotRoom(A)   │
   │                             │                       ├── ask (queued if offline) ►│ peer thread, read-only,
   │                             │                       │                            │ scope ∩ connection scope
   │                             │                       │◄── answer ─────────────────┤ (Review: waits for A)
   │◄── reply citing A's bot ────┤◄── answer ────────────┤                            │
```

Peer questions run in that connection's own peer thread with read tools only. In **Auto**
mode the answer goes back at once; in **Review** mode it waits as a draft until A approves,
edits or declines it; with replies **Off** every question is declined without running.
Before an answer leaves the host, a best-effort pass redacts strings that look like
secrets (private-key blocks, common token formats, `.env`-style assignments); it is a
safety net, not a guarantee, and the UI says so.

### 11.2 Edge `BotRoom`

One Durable Object class, `BotRoom` (`apps/edge/src/bots/bot-room.ts`), keyed
`bot1/{botRoomId}` and bound as `BOT_ROOMS` (wrangler migration `v8-bots`, after main's `v7-trust`,
`new_sqlite_classes: ["BotRoom"]`), one room per networked bot. The host engine mints
the room id. The room learns it from `?room=`, which the Worker adds to every forwarded
request.

| Table | Contents |
|---|---|
| `meta` | `owner` (user id, claimed on the first publish), `room`, `profile` `{name, ownerName, ownerAvatarUrl?}`, `host` (device id), `paused` |
| `invites` | id, `sha256(secret)` (hex), created, expires, max uses, uses, revoked |
| `connections` | id, peer room id, peer name, owner name and owner photo URL, created, revoked, the invite it came from, and `link_pending` (`added` or `revoked`, until the host acks it) |
| `inbox` | questions addressed to this bot: exchange id, connection, `text` (dropped once the host acks it), state, sent, acked |
| `outbox` | questions this bot asked: exchange id, connection, state, the answer `text` (dropped once acked), answered, the state the host last acked |

The per-connection limits count `inbox` and `outbox` rows, so there are no separate
counters: settled rows stay a day without bodies, then go. An exchange not settled 7
days after it was sent expires in both rooms (both use the asker's `sentAt`); an alarm
fires at the next such deadline, and every request sweeps first. A settled answer the
host never pulls is dropped after 7 days. Expired invites are dropped after 30 days.

### 11.3 Routes

All routes sit behind bearer verification as one `ROOM_ROUTES` entry with prefix `bots`
(closed: anything else under `/bots/:id/` answers 404):

| Route | Caller | Does |
|---|---|---|
| `POST /bots/:id/publish` | owner | Claims the room on first use; sets `{name, ownerName, ownerAvatarUrl?, hostDeviceId, paused}`. A photo URL off the avatar hosts is dropped, not refused. A changed name, owner name or photo is sent to every connected room (`/peer/profile`), which updates its row and queues another `added` link for its host. |
| `GET /bots/:id/inbox` | owner's host | `{entries: [frame…], push: true}`: pending link changes, unacked questions, and the states and answers of its own questions (at most 100 of each). `push` says the room repeats unacknowledged nudges (§11.8), so the host may stop polling it every minute; Workers before it leave it out. |
| `POST /bots/:id/invites` | owner | `{ttlMs?, maxUses?}` (defaults 7 days and 1; clamped to 10 min–30 days and 1–100) → `{inviteId, code, createdAt, expiresAt, maxUses}`, `code = <botRoomId>.<secret>` once. |
| `DELETE /bots/:id/invites/:inviteId` | owner | Revokes an invite. |
| `POST /bots/:id/connect` | owner of `:id` | `{code}` → `{connectionId, peer, createdAt}`: redeems a peer's invite on behalf of bot `:id`. |
| `DELETE /bots/:id/connections/:cid` | owner | Revokes a connection on both sides. |
| `POST /bots/:id/ask` | owner of `:id` | `{exchangeId, connectionId, text}` → `{exchangeId, sentAt}`. The engine mints the exchange id, so a retry is the same exchange. |
| `POST /bots/:id/answer` | owner of `:id` | `{exchangeId, status: "answered"\|"declined", text?}` → `{delivered}`. |
| `POST /bots/:id/state` | owner of `:id` | `{exchangeId, state: "working"\|"awaiting_review"}`: progress, forwarded to the asker. |
| `POST /bots/:id/ack` | owner of `:id` | `{asks?: [exchangeId], states?: [{exchangeId, state}], links?: [connectionId]}`. Acking an ask marks it `delivered` for the asker. |

Errors are `{error, message}`: `not_published` and `no_connection`/`no_exchange` (404),
`forbidden` and `same_owner` (403), `invite_invalid` (404, one answer for wrong, expired,
revoked and used-up codes), `already_connected` and `settled` (409), `too_large` (413),
`too_many_in_flight` and `rate_limited` (429), `paused` (503).

The rooms call each other at `/peer/redeem`, `/peer/ask`, `/peer/answer`, `/peer/state`,
`/peer/profile` and `/peer/revoke`. No `ROOM_ROUTES` entry reaches these paths, and a room refuses them
on any request that carries the Worker's user header.

### 11.4 Trust chain

A caller can only act through a bot it owns: every route checks the room's `owner`, the
claim-then-owner-only rule ChatRoom and DeviceRoom use. Cross-user traffic moves **DO to
DO** over internal paths the Worker never routes: `ask` checks the connection and rate
limits on both sides before queueing; `connect` redeems the hashed secret in the peer room;
revocation deletes both sides. Neither user's bearer reaches the other's room, and a peer
cannot address a room it is not connected to.

As built: every peer call names the calling room, and the callee accepts it only for a
live connection it recorded with that room. `connect` refuses a code from a room of the
same owner (bots of different people only) and a second live connection between the same
two rooms. A room nudges devices as its owner, and a DeviceRoom accepts only its own
owner, so a room published onto someone else's device id nudges nothing. A peer that
can't be reached on revoke keeps a dangling connection, but the revoking room refuses
every question on it.

### 11.5 Delivery and wire shapes

Bots open no socket of their own. A BotRoom that queues an entry sends the host's
DeviceRoom a durable nudge, and the host pulls with `GET /bots/:id/inbox`; entries stay
until acked after the engine has written them down. Exchange state flows back as
`queued → delivered → working → (awaiting_review) → answered | declined | expired`.

```
ask      {t:"ask", exchangeId, connectionId, text, sentAt}
answer   {t:"answer", exchangeId, connectionId, status:"answered"|"declined"|"expired", text?, answeredAt}
state    {t:"state", exchangeId, state}
link     {t:"link", connectionId, op:"added"|"revoked", peer?:{botRoomId, name, ownerName, ownerAvatarUrl?}, inviteId?}
```

`inviteId` names the invite a peer redeemed, on the inviting side. The codec is
`cypher_proto::bot_wire` and `apps/edge/src/bots/bot-frames.ts`, both pinned by
`protocol/vectors/bot-frames-v1.json`. Limits: question ≤ 8 KiB, answer ≤ 64 KiB (UTF-8
bytes); per connection 30 questions an hour, 200 a day, 3 in flight, checked by both
rooms.

As built: the nudge is `POST /nudge {botRoomId}` on the host's DeviceRoom (sent DO to DO
as the room's owner). It reaches the host as a device frame of kind `bots` with payload
`{botRoomId}` (`cypher_rpc::device_room::BOTS_NUDGE_KIND`; older engines skip the unknown
kind) or, while the host is offline, waits in `pending_bot_nudges` (at most 64) and is
replayed when the host joins. The host relay hands it to `Bots::bots_nudged`
(`HostRelayConfig::with_bots_nudge`). A room nudges on a new link, question or answer;
progress states don't nudge.

### 11.6 Privacy

Bodies cross the Edge in plaintext and rest in DO SQLite until acked or expired, as chat2
transcripts do today, and the UI says so. End-to-end encryption with per-bot X25519 keys
exchanged at redeem time is a later phase; it needs no new routes, only opaque `text`.

As built, the scrub (`bots/network/scrub.rs`) redacts PEM private-key blocks (an
unterminated one to the end), AWS key ids, GitHub, Slack, `sk-` (OpenAI, Anthropic),
Stripe and Google API keys, JWTs, `Bearer`/`token` values of 20+ characters, URL
credentials, `.env` lines whose name contains secret, token, password, api key, private
key, credential or access key, and quoted JSON/YAML values under such names. Names stay;
values become `[redacted]`. Review drafts are scrubbed before the owner sees them; the
owner's edited text is sent as written.

### 11.7 Groups

First a group is the owner's label over their own connections (a `botGroups` registry
row), which `ask_group` fans out to. Later a `GroupRoom` DO holds shared membership:
joining by one invite connects a bot to every member, with the group's default policy,
which each member can narrow. Not built.

### 11.8 The host engine (as built)

`crates/engine/src/bots/network.rs` and `network/` serve the bots hosted on this device.
`EngineCore` attaches the Edge client (`HttpBotEdge`, a fresh bearer per request) when
the engine has an Edge; tests attach a fake through the `BotEdge` trait. The owner name
peers see is the signed-in profile's name, else its email, and their photo is the
profile's picture (GitHub or WorkOS). Another person's devices load that photo, so it is
kept only from the identity providers' avatar hosts (`avatars.githubusercontent.com`,
`googleusercontent.com`, `gravatar.com`, `workoscdn.com` and their subdomains), checked
by the publishing engine, the Edge, the receiving engine and the app; anything else shows
the person's initial. The app shows the photo on connection rows and pages, beside each
recent question and on the review page. An `added` link for a connection the engine
already has updates its peer (a republished name or photo) without logging a new
connection.

- **Room.** A bot's room id lives in `<store>/bots-network/<botId>.json` with the profile
  last published, beside the bot folders, so it survives a recreated folder. The first
  `CreateBotInvite` or `RedeemBotInvite` mints and publishes it; a rename or pause
  republishes. A room id someone else already claimed is replaced once.
- **Invite.** `CreateBotInvite {botId}` publishes, creates the invite on the Edge and
  writes a `BotInvite` row (never the code). `RedeemBotInvite {botId, code}` publishes,
  calls `connect`, and writes the `BotConnection` row (reply mode Auto, no narrowed scope)
  with a `ConnectionAdded` activity. The inviting host writes its own row from the
  `link added` entry and counts the invite's use.
- **Loop.** One host task wakes on a nudge, on any bot record change (debounced 300 ms),
  on a DeviceRoom host join and every 60 s. Each pass acts on owner edits, then pulls a
  room when it was nudged, at engine start, after the DeviceRoom host socket (re)joined,
  or when it has live connections or waiting questions and was last pulled 15 minutes
  ago (its last page said `push`) or a minute ago (it did not: an older Worker). Pulls
  run one at a time, and every handler is idempotent, so a replayed entry is harmless.
  Entries are acked only after their rows are written.
- **Repeated nudges.** A room whose nudge the DeviceRoom handed to a host socket (which
  may have died unseen), or whose nudge call failed, nudges again from its alarm while
  anything stays unacknowledged: after 15 s, 30 s, then 60 s eleven times, then every
  15 minutes, for about a day. A nudge queued for an offline host is left to the
  DeviceRoom's replay on join; a refused one (no such device, someone else's) is not
  repeated. The ack that empties the inbox ends it. Progress states (`delivered`,
  `working`, `awaiting_review`) nudge the asking host too.
- **A peer's question.** `ask` writes an Incoming `BotExchange` (Delivered) and is acked;
  then, unless replies are Off (declined at once, no run), the host posts `working`,
  creates the connection's peer thread on first use (a hidden chat with
  `BotChat::thread(bot, Peer, Peer{connectionId})`, the bot folder as cwd and the bot
  chat's config with a read-only sandbox, recorded as the connection's `threadChatId`)
  and queues a Run there: `Question from "<bot>" (<owner>'s bot):` and the question, with
  message id `peer-<exchangeId>`. The reply is the turn's last assistant text, once a
  later question started or the session row settled after it. A failed or
  10-minute-long run is declined. The reply is scrubbed, then sent (Auto, `Answered` and
  a `PeerAnswered` activity) or stored as the draft with `awaiting_review` (Review).
  Questions left Delivered or Working by a restart are picked up again, and a question
  already in the thread is not asked twice.
- **Review.** When the owner writes `review` on an awaiting exchange (`reviewBotExchange`),
  the host sends the edited text, or the draft, or declines. An answer the Edge refuses as
  gone (404/409) settles the row as Expired; a network failure retries on the next pass.
- **Revoke.** `revokeRequestedAt` on a connection makes the host call `DELETE
  connections/:cid`, set `revokedAt`, log `ConnectionRevoked` and expire its waiting
  questions. A `link revoked` entry does the same on the other side. A deleted bot's
  live connections are revoked by its old host, which still holds the room file. An
  invite's `revokeRequestedAt` makes the host revoke it on the Edge and set `revokedAt`.
- **Asking.** `ask_bot` publishes if needed, posts `ask`, writes the Outgoing exchange
  (`PeerAsked` activity), and waits for the pull that settles it, pulling itself every
  15 s in case a nudge is lost. An answer marks the calling thread tainted
  (`Taint::mark`, "<bot> answered in this thread").
- **Bounds.** Rows are clamped before every write (answers to `ANSWER_MAX` characters;
  the owner's edit in review is refused over it instead, §6.7);
  at most `KEEP_EXCHANGES` exchanges and `KEEP_ACTIVITY` activity entries per bot, the
  oldest settled ones going first.

## 12. Cost

Durable Object requests bill 1:1 over HTTP and 20:1 for inbound WebSocket messages, and
duration bills while an object is awake (docs/operations/cloudflare-billing.md).

- **No idle cost.** No per-bot socket or heartbeat: one exchange is about 6–10 billed
  requests and 15–25 rows written, and nothing bills between exchanges.
  As built, one deviation: besides the nudge, the host pulls each room with live
  connections, a safety net for a lost nudge: every 15 minutes (about 96 requests a
  day per networked bot) now that rooms repeat unacknowledged nudges, every minute
  (about 1,440 a day) from a Worker that predates the repeats
  (docs/design/do-cost.md B1).
- **The real cost is the runs.** Every thread syncs through chat2 like any chat. A peer
  question costs about two agent turns; an orchestration costs its own turns plus its
  workers', the same as running those sessions by hand.
- **Search stays local.** Scanning or indexing reads stored snapshots and never holds
  chat2 rooms open.
- **Bounded worst case.** Rate limits per connection, the routines' minimum interval
  and limits per orchestration cap a runaway loop.

Measure the network with `scripts/ops/edge-billing-local.mjs` against two dev engines
before it ships.

## 13. UI

Built:

- **Workspaces** (§13.1): bots are a mode of the main window with three areas: a sidebar
  of cards that say where things stand, the bot chat in the middle, which only announces,
  and a detail panel on the right, where everything is read and decided in full. It
  replaced the P0 bot strip and the header's New project / New bot menu.
- **Bot palette** (create and edit), drawn like the Quick Chat and Add project palettes: a
  frosted header band, the form on the left (name beside a live avatar; thirteen robot
  faces, 38 symbols or the initial, and a colour; one Permissions box, reading first
  (project access, conversations, archived sessions) then acting (*Work directly*,
  *Coordinate*, *Steer others' sessions*), with an access summary under it;
  instructions), a "Run on device" rail on the right (fixed after creation), and a
  Cancel / Save footer with Delete when editing. New bots start with *Work directly* and *Coordinate* on.
- **Bot conversation:** the Workspaces board's middle card, wearing the bot's avatar.
  A new bot opens on a start screen with a 2×2 grid of
  suggested questions. Bot tool calls read as what they did ("Read session · <title>";
  "Proposed a plan · read 2 sessions"), and cited `cypher://session/<id>` links open the
  session (a link to one of the bot's hidden threads opens it read-only in the panel).
- **Plan card:** a `propose_plan` call draws a compact card from the plan's record: its
  tile, the title over "Plan · N steps · <project · device>" (the place named when every
  step shares it), and "Awaiting approval". While it waits, a line of the summary and a
  footer with Details, Reject and Approve. Once decided the card is one row: Approved or
  Rejected, and Details. It never shows steps, progress or the result: Details opens the
  plan's page in the detail panel, which has them (and Edit, which rejects the plan and
  starts the owner's reply asking for the change). A refused call stays an ordinary chip,
  marked failed: flagged an error, or, from builds before that flag, answered with anything
  but the engine's acceptance (`The plan "<title>" (work <id>) is waiting…`). A call the
  plan's record names (its answer lost to a timeout) is a card either way.
- **Routine card:** a `save_routine` call that went through draws one row: the routine's
  name over "Routine · <schedule> · in <project>" and "Saved", read from the routine's
  record (found by the id the tool's answer gives, since the doc keeps a workspace
  tool's first lines of output but not its input). It opens the routine's page.
- **Result notices** (§6.8): a routine's run or a plan's end is one compact card (the
  job's mark, its name, Done / Failed / Stopped), followed by the bot's own one or two
  sentences about it. The card opens the result in the detail panel.
- **Late answers** from another bot read under an attribution row ("Answer from …") over
  the text rendered like any answer.
- **Worker sessions** and project routines' sessions are listed in their workspace, under
  their project, and open live in its detail panel. The Sessions view does not list them.

- **iPhone and iPad:** the whole Workspaces surface (§13.2).

Planned:

- **Push notifications** for plans, approvals, asking sessions and reviews: sent by the
  Worker as `input` notices of the workspace's chat naming the item
  ([notifications.md](notifications.md)); the iPhone app does not yet open the item
  from the alert.

### 13.1 Workspaces

Bots and projects are two modes of the window, so project work and bot work never share
the sidebar. One switcher, the sidebar's logo, picks the view:

| | Sessions view (Projects mode) | A workspace (Workspaces mode) |
|---|---|---|
| Logo | **Cypher** ⇅ | **Cypher** `Atlas` ⇅ (the workspace as a soft tag in its colour) |
| Sidebar | Project and session cards, as today | The workspace's cards: where things stand |
| Middle | Session tabs | The workspace's chat: what was proposed and what ended |
| Right | The session dock | The detail panel: one item in full, with its decisions |
| Header `+` | New project | New workspace |

```
A workspace
┌ sidebar: status ───┐┌─── chat: notices ─[◨]┐┌─ detail: in full ─┐
│ Cypher [Atlas] ⇅   ││                       ││ Fix rounding ›    │
│ Needs you  2       ││ ▢ Plan · Fix rounding ││ Run this command? │
│   Run npm test     ││   Approved  Details › ││   npm test        │
│   Plan: Release    ││                       ││ [Deny] [Run once] │
│ Work               ││ ▢ Morning brief  Done │└───────────────────┘
│   Fix rounding     ││ Three sessions moved; │┌───────────────────┐
│   Step 2 of 4 ▓▓░░ ││ nothing needs you.    ││ Plan to approve   │
│ Routines           ││                       ││ Release 0.5       │
│ Projects           ││    ( ▲ 2 need you )   ││ [Reject] [Approve]│
│   billing          ││ [ Ask Atlas…        ] │└───────────────────┘
│     Fix rounding ● │└───────────────────────┘
└────────────────────┘
```

**Each area has one job.** The chat **announces**: a plan was proposed (decide here or
open it), a plan or a routine's run ended (how, in a word, with the bot's sentence or two).
It holds no card that changes while work runs. The sidebar **shows where things stand**:
what needs the owner, each running plan with its progress ring and current step,
routines with their next run, and the sessions the workspace runs in each project. The
detail panel **holds everything in full**: a plan's steps and result, a routine and its
runs, a session live, and the one page where everything that needs the owner is answered.
Every row and card opens the panel; nothing opens outside the workspace.

**Switching.** A click on the logo opens one list: **Sessions** (the projects view, the
default) first, then every workspace by name with what it is doing (a Needs-you count, a
spinner while its chat or a plan of its is running, "paused", an offline host), a check on what shows now, then New
workspace; past five rows it leads with a search field. Type to filter, ↑↓ and Enter to
pick, Esc to close; a right-click on the tag or a workspace row opens its Open /
Settings… / Delete… menu. The chosen workspace follows "Cypher" as a soft tag: its face
and name in its colour on a faint wash of it. An amber count beside it says what needs the owner in
workspaces not shown: all of them from the Sessions view, the others from a workspace.
Each view keeps its own state: the workspace that was open, the session tabs and their
layout. Sessions a workspace started are listed in that workspace only (a session started
before chat rows said who started them shows in the Sessions view, marked "by
<workspace>", until its workspace's host stamps it). Project windows have only the plain
wordmark.

**No status card.** Who the bot is reads from the logo's tag and the chat header, what it
may do from its settings (Permissions), and its pause and settings buttons sit
in the chat header where a tile keeps its actions. Under the header a single quiet line
appears only when something is off, the way the project sidebar marks only an offline
host: "Bob is paused" (with Resume), "<device> is offline", or "The last run failed".

**The cards** below it describe the current bot, top to bottom:

| Card | Shows | Opens in the detail panel |
|---|---|---|
| **Needs you** | Everything that waits on the owner, one row each: the bot's own question, actions awaiting approval, sessions the workspace runs that are asking (a permission prompt, a question), plans awaiting approval, and answers to review | The **Needs you page**: a card per item, answered in place (below). A row opens the page on its card |
| **Work** | Running orchestrations, each with its progress ring (below), its current step ("Step 2 of 4 · Run the tests") and the time it has run; approved plans that have not started yet ("waiting": for a free slot, or a paused workspace); then the last three that ended, with their outcome mark. "N more" brings in everything that ended, rejected plans included | The orchestration's page (below) |
| **Routines** | Its routines in order of next run, one line each: a mark, the name, and at the right when it next runs ("in 3h", "Mon", "off", "manual") or, while a run is under way, how long it has gone. The mark alone carries the state: the progress ring while it runs (amber and still when its session waits on the owner), a red mark when its last run failed, else the glyph of its kind (the workspace's repeat, a project's code). Those running and the next three show, then "N more". The header's **+** (on hover) adds one | The routine's page (below), or its form |
| **Projects** | Each granted project, and under it the sessions the workspace runs there (a plan's workers, a project routine's), newest first, each with its state as a mark at its left (the ring while it works, the amber question mark while it asks, a check when it finished unseen, a red mark when it failed, none at rest) and when it last moved at its right; per project, those working or asking and the newest three of the rest, then "N more" | A project's row: its page (its device beside the title, the folder on hover; the workspace's sessions there, the owner's sessions it reads, its work and its routines there). A session's row: the session, live |
| **Connections** (P4; "network" in code) | One line per connected workspace. Its mark, at the left, says how it stands: an amber paper plane when an answer waits for review (its own mark: the question mark is a session asking), the ring while a question is on its way either way, else the person's photo. Then the person's name with their workspace's name quieter beside it, and at the right when the last question was, or "off" when replies are off. A wait on the other side (their answer, the sending of a reviewed one) can last days, so its ring goes round for its first minute and then holds still; while this workspace writes an answer it keeps going. Those with something under way show first and always, then three, then "N more". While an invite code is open it keeps one quiet last row ("Invite open · 4d left"). The header's **+** (on hover) opens the connect page | A connection's page, the connect page, or an answer to review (all below) |

**Needs you is one page.** Whatever waits on the owner, wherever it comes from (the bot's
own chat, a plan, a worker session of a plan, a routine's run in the workspace or in a
project, a connected workspace), is listed in one place and answered there. The page
stacks a card per item, most pressing first. The cards stand in the panel's column on
their own, each shaped like the chat's card with its buttons at its foot under a
hairline: the page has no frame or title around them, and it scrolls. Each card names its source ("Fix invoice
rounding › Migrate tables", "Nightly tests · routine", "Plan to approve"), says what is
asked, and holds the buttons that decide it:

- **A permission prompt** of a session: its question, the facts the permission extension
  gives (the command or path, why, what a lasting approval would cover), a change or
  input block (its first lines), and the extension's own options, weighed as the
  session's own card weighs them (the narrowest approval filled, broader ones outlined,
  Deny quiet, Deny and stop in red). They share one line, the refusals at the left and
  the approvals at the right. In a panel too narrow for every label, options fold to
  icons with their label as the tooltip, only as far as the line needs: first the two
  refusals (a cross, a red stop square), then the broader approvals from the broadest
  in (a shield for "Always…", a chat bubble for "…this chat"). The narrowest approval
  always keeps its label.
- **A question**, answered in the card whatever it takes (docs/design/commands.md §13):
  one question with answers to choose one of has each answer as a button, and a click
  answers; several answers to pick are toggles under it, a typed answer goes in a field,
  the optional comment after a pick shows the pick with Skip and Send, and a batch
  steps through its questions ("2 of 3", Back, Next) and sends every answer at once. The
  card runs the composer's own question model and sends the same `RespondInput`.
- **A plan** to approve: its line and summary, with Details, Reject and Approve.
- **An action** awaiting approval (§4.3): what and why, with Decline and Approve.
- **An answer to review**: the question, and the way to its review page.
- **The bot's own question**: a line of it, and "Answer in the chat".

An answer is the same owner field or queued command the item's own page writes, so the
card leaves the page once its record says so, and every count follows: the sidebar card,
the strip, the switcher's list and the logo's amber count. When the owner decides the
last card on the page, the panel slides shut as that decision lands (a page emptied by
decisions made elsewhere stays open); opened with nothing left, the page says the owner
is caught up. Two things say something waits: the sidebar's **Needs you**
card, always first, and an **"N need you"** pill floating over the bot chat's composer.
Both only open the page. The pill is the twin of the transcript's "Scroll to bottom"
pill (the same raised capsule, its bell in amber) and shares its centred row, so the two
sit side by side when both show. A session's card also has the way into the session
itself.

**Shortcuts** sit pinned at the bottom of the sidebar, below the cards, which scroll above
them: buttons, each an icon and a short label, wrapping; with none, the area isn't drawn. A
shortcut is a request the owner makes often. Clicking it opens a confirmation dialog
with the request; only **Send** posts it to the workspace chat (the draft stays).
If the request holds `{input}`, the same dialog asks for that text. Unless the request
is just the blank, it is optional: left empty the blank drops out with the spaces around it ("from branch
{input} to main." sends "from branch to main."; punctuation a leading blank leaves behind
goes too). Nobody
builds shortcuts by hand: the owner asks the agent in the workspace chat ("make this a
button", "rename the Fix button"), and it keeps them with `save_shortcut`, `delete_shortcut`
and `list_shortcuts`, and offers one when the owner keeps asking the same kind of thing. A
chip's menu only moves or deletes it. Shortcuts are `botShortcuts` registry rows
(`BotShortcut`), per workspace and synced; the owner's devices write only their order and
deletion (`Mutate orderBotShortcuts`, `deleteBotShortcut`), and they are deleted with their
workspace.

**Lists live in the sidebar; the panel is for details.** Every card keeps a short list by
one rule: what is under way always shows (a running plan, a routine mid-run, a session
working or asking), then three of the rest (the last plans that ended, the next routines
to run, a project's newest sessions). Needs you, whose every row waits on the owner,
shows five. When a list holds more, its last line is a small faint "N more" under the
titles: a click brings the rest in, in place, and the line becomes "Show less". The panel never shows a card's list (there is no Work,
Routines or Projects list page): a row opens that item's page.
**Marks at the left, a note at the right.** On every card a row's state is its mark, in
the one column under the card titles: a ring for what is under way, amber for what waits
on the owner, a check, a red mark or a stop square for how it ended, and otherwise the
glyph of what it is (a routine's kind, a person's photo; a session at rest has none).
The right end of a row is only ever one quiet note: a time, an age, "off", "waiting".
A state never sits at the right in place of the time.

What is expanded is kept for this window only, like the folds. One card has a page of
its own that is not a list of its rows: **Needs you** (the page that answers its
items, opened by any row and by the arrow at its header's end; its "N more" still
expands the card in place).

There is no Activity card: it mostly repeated Work, Routines and Connections. The full audit
log, filterable as Plans, Sessions, Routines, Memory or Connections, opens from the chat
header's activity button. A card with nothing to show is not drawn. **Needs you** always comes first, so attention
items are never below the fold. One card floats at a time, the open panel item's; with
the panel shut none does. A click on a card's header folds the card to that one row and back, as a project card's does (for this window only, like the project cards); a row opens that item.

**The chat** is the bot conversation: the owner instructs the bot here. Besides their
exchange it holds only notices: a plan's compact card, a saved routine's and a result
notice's (§6.8), each one row or little more, each opening the detail panel. Progress never shows here. Like
a session it has a tile's rail in its top-right corner: a terminal in the workspace's folder, and the session
dock with Files and Git over the workspace's folder and each project it is granted on its host (a picker in
the surface's header switches; see [Files › Workspace chats](../features/files.md#workspace-chats)). A file
reference in a reply opens there, in the project it resolves in. The workspace's hidden threads have neither.

**The detail panel** slides in from the window's right edge and the chat narrows to make
room. Its left edge drags to resize it (340 to 760px, never squeezing the chat below
380px); a double click restores 420px, and the width is saved with the UI settings. It shows one item in full with its actions, and opening
another row replaces its content; the opened row stays highlighted in the sidebar. The
right side is for details, one at a time: the panel and the chat's dock never show
together, and opening either shuts the other. The rail's side panel button stands for
both: it shuts whichever is open (Esc closes the panel too), else opens the one shown
last, the panel on what it last showed or on Needs you. An item is one card under its
title; the panel has no close button of its own.

**A session opens live in the panel.** A session the workspace runs in a project (a
plan's worker, a project routine's) is an ordinary coding session, so the panel shows it
as one: the transcript and its own composer, where the owner reads it, steers it, stops
it and answers its question card. Its header names its project and leads back to the
plan or routine it belongs to. There is no Git / Files dock or terminal in the panel. The
workspace's own hidden threads (an orchestration's, a workspace routine's, a
connection's) still open read-only: nobody writes there but the workspace.

**The progress ring.** A running plan's mark is one ring that says how far it is and
that it is alive. The steps done are an arc from twelve o'clock over a faint track, in the text's
ink (near black on light, near white on dark), not the accent: colour is kept for what
needs the owner. Once
per 1.6s a comet leaves the tip of that arc, stretches as it speeds round the part still
to do, crosses the finished arc as a glint and is taken back in at the tip, where the ring
rests for a beat; with no step done it circles alone, a plain spinner. The ring turns
amber and holds still while a step waits on the owner, a paler grey while the plan is stopping,
and is an empty ring while an approved plan waits to start. It holds still under reduced
motion (`kit/progress_ring.rs`).

**A work item's page** says each thing once, and nothing it can leave out: a count, a
time or a sentence that another part of the page already gives is not shown again. It has
its own header, with every control at the very top:

- **The bar:** at the left its status, the mark and a word in its tone (Awaiting approval,
  Waiting to start, Running, Waiting on you, Stopping, Done, Failed, Stopped, Rejected).
  Its times (proposed, approved, started, ended, how long) are the status's hover card and
  nowhere on the page. At the right every button: its coordinator (the hidden session that
  runs the plan and starts each step's sessions, read-only), Delete once it ended, the pen
  (reject and start the reply that asks for a change), Reject and Approve while it waits,
  Stop while it runs (a second click confirms). The page has no footer.
- **Title**, and under it only the project, when every step that names one names the
  same; it opens the project's page. No step count or progress line: the steps show it.
- **The request** as a quote, and the plan's **summary**, only while the plan awaits
  approval, where they are what the owner decides on. Afterwards the title stands for the
  request, which is its tooltip.
- **Result**, once it ended and wrote one: before the steps, with Copy on hover.
- **Steps** on one rail, under a heading only when a result stands above them. A step
  shows its state, title and duration (exact times on hover). Where steps work in
  different projects, each names its project quietly before its duration ("web-api · 2h
  10m"): the name alone, with the device added only when it is another machine (the
  tooltip has both). **A step with one session is the way into it**: no row repeats its
  title and state under it, a click on the step opens the session, and what it reported
  shows in full while it is under way and on one line after. A step with several
  sessions lists them while it is running, asking or failed, each a row of its status
  mark and title that opens the session (its state in words is the tooltip); otherwise
  it keeps to its title and one line of what it reported, and a click opens or closes
  it. Every step of a plan still to approve is open on its description. Agent-written
  text renders as markdown.

**A routine's page** follows a work item's: every control at the very top, each thing
said once, and nothing that is the default.

- **The bar:** at the left how it stands, its mark and a word or two: Running, Waiting on
  you, Starting…, how soon the next run comes ("Next in 3h"; the exact time is the
  tooltip), the time itself for a once-only one ("Tomorrow 09:00"), Manual, Off, Done (a
  once-only one that ran), or Workspace paused. At the right the Enabled switch (for a
  routine on a schedule), Run now, Edit, the last run's session and Delete.
- **Title**, then one line of how it is set up, each part only when it is not the
  default: the schedule ("Weekdays 09:00"; none for a manual routine, just "Once" for a
  once-only one), the project it runs in (and its device when that is another machine),
  "own worktree", the model. A manual routine in the workspace on the default model has
  no line.
- **The prompt** as a quote.
- **Last run**, once one has ended: when (with Failed or Skipped in words, a check for
  one that went well; "Run by hand" is the tooltip) and what it said, as markdown. A run
  under way is the status's to say, so it has no section.

Its form follows the same rule: the schedule kinds take their row without a label of
their own, the line at the schedule's foot says how soon the next run comes rather than
the day and hour its fields already show, and a project names its device only when that
is another machine.

**A connection's page** follows a work item's and a routine's.

- **The bar:** at the left how it stands (Waiting on you while an answer waits for review,
  Answering, Waiting for Dana, Replies off, Disconnecting…, else Connected; since when is
  the tooltip), led by the person's photo, or the ring or the amber paper plane while something
  is under way. At the right the reply mode as one button naming it (Auto, Review, Off),
  which opens the three with what each does; its thread, when this device lists it; and
  Disconnect (confirmed).
- **Title:** the person. Under it one line: their workspace's name and what its questions
  can read ("Harbor · can read billing, web-api", "… everything Atlas reads"). It is
  always said, the default included: it is the fact a connection turns on. A click on
  the line opens the choice in place under the header (all the workspace reads, or only
  the projects ticked).
- **Body:** only the questions between the two, newest first (the last eight), with no
  heading. Each is one row: an arrow for its direction (who asked whom is its tooltip),
  the question in at most two lines, and at the right the amber paper plane when its answer
  waits for review, the ring while it is on its way, "declined" or "expired" with its
  age, else just its age (exact times on hover). A click opens the answer in place, as
  it went (the owner's edit when there was one), or a line saying why there is none;
  the one waiting for review opens its review. There is no page for a single question.
  The rings here follow the card's rule: a minute of movement for a wait on the other
  side, then still.

**The connect page** (the card's +, its hint, the open invite's row): *Invite someone*
(Create invite code, then the code once with Copy and its expiry; under it the invites
still open, each with how long it has left and Revoke) and *Use their code* (paste,
Connect). What crosses Cypher's servers is said here, once, where connecting is decided.
Signed out, it says to sign in.

**An answer to review** (from Needs you, or its row on the connection's page): Decline
and Send at the top beside the paper plane and "Answer to review", who asks, their workspace and when, the
question as a quote, and the draft to edit. Once decided it shows the connection's page
with that question open.

**A result opens in the panel.** A result notice's card opens the plan's own page while
the plan's record is kept, else (and for a routine's run) a page with how it ended,
when, and what it wrote in full, with the ways on to the routine and its session.

Every panel page shares one layout, so a page says each thing once:

- **Header:** the item's glyph and title, no subtitle. Actions on the item itself (open
  its session, run, edit, delete, revoke) are icon buttons at the header's end.
- **Facts:** label and value rows (Status, Project, Request, Plan, Result, Schedule,
  Model…). Status is coloured text with a small glyph, never a badge. A project named
  by every step is named once, as a fact; a request that repeats the title is left out.
- **Lists:** a small caps label (Steps, Sessions, Connections…) only where a page holds
  more than one list.
- **Decisions** (Send, Save) sit in a footer pinned to the panel's foot, the primary
  button last, with at most one short note. A work item is the exception: its
  decisions (Approve, Reject, Stop) are in the bar at the top of its page.
- Editable fields alone keep a grey well; read-only text is a fact.
- **Empty:** a panel with nothing to list says so in the middle of the space under its
  header (a quiet glyph, a short line, a hint, and an action where one helps); what it
  still shows above, like Activity's filter, stays on top.

Behaviour:

- Cards update live from the engine (`WatchBotRecords`: work, routines, notes, the
  audit log); they hold no state of their own. Resolving an item anywhere updates every
  count: the card, the switcher list and the logo's amber count.
- Settings stay in the palette; no card edits permissions itself. Besides the avatar,
  permissions and instructions, the palette holds **Plans** (time limit, plans at once,
  sessions per plan) and **Sessions it starts** (model, thinking, Fast mode; "Default"
  follows the workspace chat). The routine form has the same three rows for its runs. A
  running plan's page has **+1h** beside Stop; within 15 minutes of its limit it says how
  long is left, in the warning colour. iOS has the same in the settings sheet, the
  routine form and the work page's decision bar.
- Usage meters and embedded transcripts are left out: rows link to the thread or session
  instead.

As built, beyond the table:

- **Needs you** lists, most pressing first: the bot chat waiting on the owner, actions
  awaiting approval, sessions the bot started that are asking (whatever their work did
  since: an orchestration can end while its session's question stays open), plans
  awaiting approval, and review drafts: decisions only, and the only place in the sidebar
  they are listed (other cards show state; Network says "N to review" in amber and opens
  them). A failed routine is state, marked on its routine.
- **Sessions the workspace runs** never appear in the Sessions view, its tabs, or the
  `@` mention list. `Chat::workspace_session_of` names their workspace (a worker by the
  row's `startedBy`, a project routine's session by its marker). Opening one from
  anywhere (a link in an answer, a step, a banner) switches to its workspace and shows
  it in the panel. They ring and badge only when they ask: what they finish is their
  workspace's to report (the result notice).
- **The bot learns where its plans stand.** Approval, progress and results happen
  outside the conversation, so each owner turn carries a short status of the bot's live
  and recently ended plans to the agent (the transcript keeps the owner's words).
- **Hidden threads** (orchestrations, workspace routines, peer questions) never appear
  in the Projects sidebar and never chime, banner or push; the panel's Thread view shows
  one read-only, the way back to its work item, routine or connection an arrow left of its
  title.
- **A routine** can be granted *Work directly* ("May run commands"), only while the bot
  has it; anything that needs approval waits for the owner in Needs you.
- **Empty cards** for Routines and Connections show only their header with a quiet
  hint. The Routines header opens the new-routine form; the Connections header
  ("Connect a workspace") opens the connect page.
- **After a delete** (a routine, finished work) or a cancelled new-routine form, the
  panel shuts: there is no list page to fall back to.
- **A side chat** opened from a selection in the workspace's chat (or in a session the
  panel shows live) opens beside the conversation inside that card, or over it when the
  card is narrow. These cards have no session rail, so the side chat's own bar carries
  its close button; closing the last one shuts the dock and gives the conversation its
  room back.
- **Signed out**, the Connections card says "Sign in to connect"; records stay visible.

### 13.2 iPhone and iPad

The phone has no engine: it reads every bot record from its replica of the registry
(the same rows the desktop watches) and is a remote control for the rest, so the iOS
app has the desktop's whole surface, laid out for a phone.

- **Home** shows the sessions or the workspaces, as the desktop's two modes: a switch
  at the top left picks the list (kept across launches) and, while the sessions show,
  carries an amber count of what the workspaces need, like the desktop logo's. A
  workspace's row has its avatar, name and one status line (what needs you in amber,
  working, paused, an offline device, else the last message); a row's menu has
  Settings…, Pause/Resume and Delete…. The list's **+** opens the settings form, which
  creates the workspace on an online device. On iPad the sidebar heads each list with
  its title and summary, where the phone's large title sits. Hidden chats
  (bot-marked threads, the sessions a workspace started and memory passes) are never
  listed among sessions, nor offered by `@` mentions.
- **The workspace** opens on its chat: the session screen with the workspace's avatar
  and name, its shortcuts as chips above the composer (tap to review and confirm,
  filling any `{input}` in the same alert; long press moves or deletes), an amber "N need you" pill in the status row, the
  quiet off-line ("Atlas is paused" with Resume, "<device> is offline"), and the start
  screen with suggested questions while the chat is empty. The chat only announces, as
  on the desktop: a plan's compact card (Details, Reject, Approve, then the decision),
  a saved routine's card, a result notice's card, and nothing for the turn that tells
  the bot a job ended; the cards open the board at their page. Held-memory cards draw as on the desktop, and bot
  tool calls read as what they did. A session the workspace runs in a project opens as
  an ordinary session, and a hidden thread read-only, each under a banner naming the
  plan, routine or connection it belongs to.
- **The board** replaces the sidebar cards and the detail panel: the toolbar's grid
  button (badged with the Needs-you count) opens it as a sheet on iPhone and as the
  inspector beside the chat on iPad. Its overview holds Needs you, Work, Routines,
  Projects, Connections, Activity and Memory; each item opens a page of its own. The
  desktop's rules hold here too. *Marks at the left, a note at the right:* a row's
  state is its mark (the progress ring for what is under way, amber for what waits on
  the owner, a red mark for a failed last run, the paper plane for an answer to send),
  and its right end is one quiet note. *Each thing once, and no defaults:* a work
  item's, a routine's, a connection's and a question's page open on how the item
  stands (its mark and a word; a tap shows its times, which the page then does not
  list), its title, and at most one line under it (the shared project; a routine's
  setup where it is not the default; a connection's workspace and what it can read).
  A work page then has the result before the steps, quotes the request only while the
  plan awaits approval, and makes a step with one session the way into it. Connections
  are rows on the overview, with the open invites on the connect page. What differs
  from the desktop is where decisions sit: on a phone they stay in a bar at the foot
  (Approve, Stop, Run now, Send), in reach of the thumb, and item actions (Delete, the
  coordinator, Disconnect) in the navigation bar. **Needs you**
  is the one place for what waits on the owner: each item is a section with its row and,
  under it, its decision (Decline / Approve, Reject / Approve, a permission prompt's
  card with the extension's options, a question's answers); the row still opens the
  item's own page. A project's page lists the workspace's sessions there, then the
  owner's sessions it reads. A result notice has a page of its own (how it ended, what
  it wrote, the way to its routine and session).
- **Memory** is in Home's account menu (the desktop's Settings › Memory) and on the
  board; a store's page watches it live (`WatchMemory` over the relay).
- **Writes.** A decision is a registry write of the same owner fields
  `mutate_bot_record` writes, so it is instant and queued offline; the host acts on it
  as it does for the desktop. Creating a workspace, settings, routine saves, invites
  and memory edits go to an online owner device over the device relay (the host first)
  and say so when none is reachable; deleting a routine or finished work falls back to
  tombstones when no device answers.

## 14. RPC

Each method is one constant plus one `SPECS` entry in `cypher_rpc::methods`.

| Method | Kind | Phase | Notes |
|---|---|---|---|
| `CreateBot` | unary, forwardable | P0 | Runs on the host: folder, bot chat and row in one batch. |
| `WatchBots` | stream | P0 | The registry's bot rows. |
| `BotTool` | unary, local | P0 | The extension's entry point; refusals come back as text for the model. Carries the Pi tool call's id (P2), and serves the engine-only `direct_tool` gate. |
| `Mutate updateBot` / `deleteBot` | unary | P0 | LWW edits; delete takes the bot's chats with it (and later its connections and room). |
| `Mutate resolveBotPlan` / `stopBotWork` / `resolveBotApproval` | unary | P2 | An owner device writes the control field (`decision`, `stopRequestedAt`, an approval's `decision`); the registry syncs it to the bot's host, whose work host acts on it. Built. |
| `SteerBotWork` | unary, forwardable | Work v2 | Live owner steer into running Work (`{workId, prompt, messageId?}` → `{workId, targetChatId, commandId}`); queues `SessionCommandPayload::Steer` on `BotWork::steer_target_chat_id()` without writing steer prose to `BotWork` registry rows. See [Work v2 §7](work-v2.md#7-e2e-safe-live-steer-steerbotwork). |
| `Mutate deleteBotWork` | unary | P2 | Deletes finished work and its background session (the sessions it started in projects stay); proposed or running work is refused until it is cancelled or stopped. The Work panel's Delete, after a confirm. |
| `WatchBotRecords` | stream | P2 | Every bot record (work, activity, approvals, notes, routines, network), for the cards and panes. Built. |
| `Mutate saveBotNote` / `deleteBotNote` | unary | P3 | Owner notes (source `owner`) and deleting any note. |
| `Mutate saveBotRoutine` / `deleteBotRoutine` / `runBotRoutine` | unary | P3 | A routine's definition (the host's fields are left alone; a project target needs *Coordinate* and the project in scope), deleting it with its sessions, and "Run now" (`runRequestedAt`). |
| `Mutate setBotPaused` | unary | P3 | The kill switch: due routines are recorded as skipped. |
| `CreateBotInvite` | unary, forwardable | P4 (built) | Runs on the bot's host: `{botId}` → `{inviteId, code, expiresAt}`; publishes the room first. The code is shown once. |
| `RedeemBotInvite` | unary, forwardable | P4 (built) | Runs on the bot's host: `{botId, code}` → the new `BotConnection`. |
| `Mutate revokeBotInvite`, `updateBotConnection`, `revokeBotConnection`, `reviewBotExchange` | unary | P4 (built) | Owner fields on the rows (`revokeRequestedAt`, `replyMode`, `scope`, `review`); the host acts on them. |
| `ListChatFileRoots` + `rootSpaceId` | unary, forwardable | built (engine) | The workspace chat's Files and Changes panels: its private folder plus each project its scope grants on the host; see [Files › Workspace chats](../features/files.md#workspace-chats). |

As built, `ask_bot` is a `BotTool` call that waits for the answer, so there is no
`BotAsk` stream, and exchanges and reviews ride `WatchBotRecords` and `Mutate`.

## 15. What must be true before each step ships

| Before | Must hold |
|---|---|
| Any second kind of thread | One role-aware run profile; origin stamped by the engine on the chat row; the "transcript text is data" instruction in every bot prompt. |
| *Work directly* | Owner threads only; permission control on with the bot's local checkouts as workspace roots; the taint rule. |
| *Coordinate* | Capabilities checked per call; an audit log of every coordination call; worker sessions limited to the read scope; plan approval; Stop that reaches every started session; limits. |
| Routines | A non-interactive run mode that denies approvals and settles as failed; the `paused` kill switch; no `ask_bot` from routines. |
| Agent-written memory | Provenance on every file and change, undo; writes after untrusted content saved but marked and checked by the next pass, and refused after another workspace's answer ([memory.md](memory.md) §7). |
| *Represent* | Peer threads read-only with no memory, no network tools and no slash commands; scope ∩ connection scope; the outgoing scrub; rate limits. |
| *Coordinate: steer* | The same as *Coordinate*, plus per-session confirmation for sessions the bot did not start. |

## 16. Phases

| Phase | Delivers |
|---|---|
| **P0: local bot** (built) | `bots` rows, the bot chat, the bot spawn mode with tool allowlist, four read tools (bounded scan), scope enforcement, palette and conversation UI, use from other owner devices. |
| **P1: foundation** (built) | Role-aware run profiles with engine-stamped origins; the untrusted-data prompt; the non-interactive run mode; the FTS index, `session_activity` and `project_git`. |
| **P2: coordinator** (built) | *Work directly*; *Coordinate: start* with `propose_plan`, orchestration threads from a brief, worktree and session tools, worker marking; the plan card, live progress beside the chat and result notices; Stop; limits including a 4-hour time budget; audit log; approvals for tainted threads. Not built: per-worker turn budgets. |
| **P3: memory and routines** (built) | The notebook, since replaced by [Memory](memory.md); the scheduler; routines in the workspace (optionally working directly) or as sessions in a project; their result notices in the bot chat; the Routines card; Needs you. Not built: event triggers. |
| **P4: network** (built) | `BotRoom`, publish, invites, connections, peer threads, `ask_bot`, exchange states, late answers, the Connections card and panels. |
| **P5: review and control** (built but notifications) | Review mode and the outgoing scrub, reviews in Needs you; *Coordinate: steer* with a per-action approval. Push notifications for reviews and plans are sent by the Worker; not built: the app opening the item from the alert, notifications for connections. |
| **P6: groups, iPhone, E2E** | Owner groups, then shared groups; end-to-end encrypted exchanges. The iOS Workspaces surface is built (§13.2); its push notifications arrive (Worker) but do not yet open the item. |

P2 comes before the network because a coordinator is useful to a single user on day one,
while the network pays off once teammates are on board.

Tests follow the repository's tiers: unit tests for scope, origin and capability checks
(including the "not found" rule, bot-chat exclusion and the taint rule), engine
integration tests with the mock harness driving bot tools and orchestrations, workerd
tests for `BotRoom` (ownership, redeem, revoke, cross-room delivery, rate limits, expiry),
shared frame vectors, and a two-user smoke with one bot each.

As built for P4: `apps/edge/test/workerd/bot-room.workerd.test.ts` (real BotRoom and
DeviceRoom objects behind the route table), `bot-frames.test.ts` and
`crates/proto/src/bot_wire.rs` on the shared vectors, `crates/engine/tests/it/bots/network.rs`
(two engines as two users through an in-process fake Edge), and `scripts/e2e-bots.sh`
(local `wrangler dev`, two headless engines, `crates/rpc/examples/bot_network_driver.rs`).

## 17. Open questions

- **Plan approval.** Approval first is decided; when does auto-start become available, and
  should it be limited to plans that only start sessions in worktrees?
- **Direct work default.** On for new bots is the proposal; should it instead be off until
  the owner turns it on?
- **Cross-device dependencies.** Which remote does the bot push A's branch to when B is on
  another device: the project's origin, or a Cypher-managed transfer over the device
  relay?
- **Fallback host.** Should a bot have a second host, so work and questions don't wait
  while the only host sleeps? This needs claim and lease logic.
- **Identity shown to peers.** The owner's WorkOS display name, editable per bot, is the
  proposal.
- **Answer provenance.** Should peers see which sessions an answer cited (titles only)?
- **Retention.** Is 7 days right for undelivered questions, and should hidden threads
  expire locally?
