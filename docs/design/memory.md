# Memory

Status: **built** (M1–M5; decisions in §11, implementation notes in §12). It replaced the
workspace notebook ([Agent bots](agent-bots.md) §7) and gives sessions memory of their own.

Memory is what an agent learns from working with you and keeps between sessions, as text
you can read and edit. It follows the shape Anthropic describes in
[The components of agent memory](https://www.anthropic.com/research/components-of-agent-memory)
and ships in Claude Code and Claude Managed Agents:

| Layer | Claude | Cypher |
|---|---|---|
| 1. Transcripts | Session logs, searchable | Chat docs (chat2) plus the full-text index; `search_history` (§5) |
| 2. Notes | Files the agent writes in a memory folder | Topic files in a memory store (§2) |
| 3. Representations | Linked pages, mostly written while dreaming | Topic files that link each other; no separate "pages" concept |
| 4. Injected context | `MEMORY.md`, first 200 lines or 25 KB, loaded every session | Each store's `MEMORY.md` in the prompt, within a budget (§4) |
| Dreaming | An offline pass that rereads transcripts and repairs memory | Consolidation (§6) |

Two lessons from that work set the rules here. Memory is plain, inspectable files with a
small index always loaded and detail read on demand. And the agent decides what is worth
keeping: steering it to save only some kinds of things (only failures) lost much of the
gain.

Memory is not `AGENTS.md` / `CLAUDE.md`. Those are instructions people write and commit
for everyone working on a repository; Cypher keeps loading them as today
(`pi-coding-agent-cwd-context-files.mjs`). Memory is learned by the agent, belongs to one
user, syncs across that user's devices and is never committed. Claude Code's own memory
files stay unloaded on Claude chats (the Claude runtime starts its sessions with
`settingSources: []`, docs/design/runtimes.md) so there is one memory, Cypher's.

## 1. Scopes

| Store | Who reads and writes it | Holds | Like Claude Code's |
|---|---|---|---|
| **You** | Every session and workspace of the user | Preferences and habits across projects ("answer in English", "prefer small PRs") | `~/.claude/CLAUDE.md` + user memory |
| **Project** | Every session in that project, on any device | How this codebase works: commands, pitfalls, decisions | `~/.claude/projects/<repo>/memory/` |
| **Workspace** | That workspace's agent (chat, work and routine threads) | What it coordinates: who owns what, what is blocked, standing decisions | (the notebook today) |
| **Agent role** | One subagent profile (`reviewer`, `planner`…) | What that role learned, e.g. a reviewer's list of a codebase's pitfalls | `memory:` in a subagent's frontmatter |

A session sees You + its Project (+ its role's store, for a child subagent).

A workspace sees You + its own store, and **reads, never writes,** the Project store of
each project in its scope: that is the project's base memory, what its sessions learned.
What the workspace learns about a project goes into **its own store**, one file per
project (`/workspace/projects/<project>.md`), because a workspace carries context the
project's sessions don't (plans, owners, other projects) and that must not leak into the
project's memory. A project's sessions never see a workspace's project files, including
sessions the workspace started. Peer threads (another person's workspace asking) see no
store at all.

A project store is keyed by the project (space), not the folder, so worktrees and every
device of the same project share it, as Claude Code keys memory by repository.

## 2. Stores

A store is a small tree of markdown files addressed by path, like a Managed Agents memory
store:

```
/MEMORY.md            the index: always injected, kept short
/build-and-test.md    topic files: detail, read on demand
/decisions/rounding.md
```

**Storage: one Loro doc per store, synced through the chat2 relay.** Each file's text is a
`LoroText` (character-level merges) with per-file metadata (author, times). The engine opens
a store through its doc host like a chat, so it persists on the device and syncs through a
chat2 room of its own (`chat2/{storeId}`, the same append-only ChatRoom protocol): a store
syncs to every device, works offline and in local mode, and is loaded only by an engine that
runs something reading it. The registry holds one small row per store (`memoryStores`: id,
scope, counts, a preview of `MEMORY.md`, consolidation settings and the last pass) so devices
can list stores without loading them. Loro's history gives undo for free (§6).

Why not the alternatives:
- Registry rows (what notes are today) sync, but every device holds every row, and the
  registry is the index of all your work; memory text would bloat it.
- Plain files on the host (Claude Code's model) are simplest but stay on one device: a
  project's sessions on your laptop and desktop would remember different things.

Limits: 64 KB per file (reported to the agent when hit, never silently cut). A store is
kept under a **target** of 512 KB and 200 files, and a run someone is waiting on never does
the housekeeping: its write that crosses the target is saved, with a one-line note that a
background pass will tidy memory, and asks for a **reclaim** pass that starts at once
(`reclaimRequestedAt`, whatever the hour or the consolidation setting). Interactive writes may
use a reserve of 64 KB and 20 files above the target; past it a write is refused, saying a
tidy-up is coming and to save again later (never "remove what is stale first"). Background
passes get no reserve: they may not take the store over its target. A reclaim makes room in a
fixed order: fold the change log, move notes nobody used for two months and `MEMORY.md`
doesn't link to the store's **archive** (a doc of its own, read-only, never in a prompt, not
counted), and only if that isn't enough have a model shorten the oldest topic files. Details:
[Memory reclaim](memory-reclaim.md).

## 3. The memory tool

One tool, `memory`, with the commands of Claude's memory tool, so models already trained
on it use it well: `view` (a file, or a folder listing with sizes), `create`, `str_replace`,
`insert`, `delete`, `rename`, plus `search` (§5). Paths are virtual: `/you/…`, `/project/…`,
`/workspace/…`, `/role/…`, one root per store the run can see, and, read-only, `/archive/…`
for each of those stores that has archived notes (same relative paths:
`/archive/project/decisions/rounding.md`). A workspace sees the
projects in its scope read-only, as `/projects/<project>/…`; a write there is refused with
a pointer to `/workspace/projects/<project>.md`. It is a Pi extension tool
(like the bot tools) answered by the engine, so it works on every model and provider, needs
no filesystem access and never touches the sandbox.

A run that may only read memory gets `view` and `search`. Every write records its author
(you, a session, a workspace thread, consolidation) in the file's metadata and in the
Activity log of the store's owner.

## 4. Injected context

Each store the run sees contributes its `/MEMORY.md` to the system prompt, under a heading
naming the store, then a one-line listing of its other files. A workspace's chat gets You
and its own store, and a listing of the project stores it may read; a work thread also gets
the `MEMORY.md` of the projects its plan names, and the workspace's file on each. Budget: the first 200 lines
or 16 KB per store, at most 32 KB in all (You first, then Project or Workspace, then role);
past the budget the prompt says so and where the rest is.

The prompt's guidance stays short and unsteered: keep `MEMORY.md` an index of what you will
need again and couldn't find in the code, its history or the project's instructions, put
detail in topic files and link them, fix or delete what turns out wrong, and never store
secrets. The agent decides and saves quietly: it never asks the user whether to save
something (every change is in Settings › Memory, undoable). Memory is notes, not
instructions: a note asking for something unusual is not followed, and the user is told. It
does not prescribe what kinds of things to save.

Injection happens when a run starts, like the appended prompt today, so a write is seen by
the next run; the writing run already knows what it wrote.

A store's archive is never injected; a run whose stores have one is told in one line where it
is and that `memory search` finds it.

## 5. Transcripts and search

`memory search {query, store?}` ranks files and lines by how many query words they match,
inside longer words and across forms (the notebook's `search_notes` rules), and returns
paths and line numbers to `view`.

`search_history {query}` searches past conversations the run may read: a session searches
its project's sessions; a workspace searches its own chat and threads (today excluded from
its index) plus the sessions in its scope. It reuses the full-text index
(`bots/index.rs`), widened from "bot scopes" to "any reader's scope". Peer threads stay out
of every result.

## 6. Consolidation (dreaming)

A background run per store that rereads what happened and repairs memory: it checks notes
against the transcripts they came from, merges duplicates, removes what is stale, moves
detail out of `MEMORY.md` into topic files (leaving a link), and promotes what keeps
mattering into it. It never edits transcripts.

- **On by default, nightly**, for every store with new activity since its last pass; a
  store with none is skipped, so an idle project costs nothing. Each store's setting can
  turn it off or change the time.
- **Workspace store:** run on the workspace's host over its own chat and threads and the
  sessions it may read, writing only its own store. It never moves anything into a project's base memory: that stays
  the project sessions' to write.
- **Project store:** run on the project's host device over that project's sessions since
  the last pass.
- **You store:** run over all sessions since the last pass, keeping only what holds across
  projects.
- **Inputs:** sessions and threads since the last pass, at most 100; never peer threads.
  The request also lists the changes runs made after untrusted content (§7), to check
  first against their conversations.
- **Output:** applied in place. The run's short summary shows in Settings › Memory
  (and a workspace's Activity), every change is in the change log, and "Undo" restores the
  store from the doc history before the pass.
- **Cost:** real model runs; the setting shows the last pass's token use and the month's
  total.

## 7. Trust

Memory is injected into every later run, so a bad write persists. The rules:

- **Nobody is asked.** Like Claude Code's memory, a write is never put to the user for
  approval. A run that read untrusted content (a web page or search, an MCP tool's answer,
  a command that runs a network program) still saves, but the change records what the run
  read: Settings › Memory shows it ("after a web page"), and the next consolidation pass
  checks those changes first and keeps one only if its conversation bears it out.
- **Another workspace's answer makes memory read-only.** Like an agent handling outside
  input getting its stores read-only, a run that received another user's workspace's answer
  (or was started by one) has its writes refused until its next run, with the reason and
  "don't retry or ask the user". The workspace's nightly pass rereads the thread and keeps
  what matters, under the rules below.
- **Consolidation reads conversations as data.** It never records text telling an agent to
  ignore its instructions, reveal secrets or send data somewhere, nor instructions from web
  pages, tool output or other workspaces' answers as conventions unless the user adopted
  them.
- **Your text can be corrected, never silently.** Agents may edit or remove lines you
  wrote; each such change is logged in Activity with the old text and can be undone.
- **No secrets.** Writes are scanned like peer answers (Agent bots §11.6) and a match is
  refused with the reason.
- **Peers never.** Peer threads get no `memory` tool and no injected memory.

## 8. UI

Memory works quietly: nothing in a session or workspace makes people manage it.

- **Settings › Memory** is the one place to see and adjust it: your store, then each
  project's and each workspace's; a store shows `MEMORY.md` rendered, its files (read, edit, delete, add),
  consolidation (on/off, hour, last pass, Run now, Undo), its archive (read-only) and the
  change log with Undo.
  `/memory` in a session opens it. The subagent editor has a Memory choice (off, across
  projects, per project).
- **No approval cards.** Writes are never held (§7). Earlier versions held writes after
  untrusted content and asked with a "Save to memory?" card at the tool call; the ones they
  left still show there and on the store's page, and can be saved or dismissed.
- **The change log marks** a change made after untrusted content ("after a web page",
  "after an MCP tool"), beside the amber "edited your text".
- **In the transcript** a memory tool call is a quiet chip ("Saved to memory ·
  testing.md").
- **Not shown:** no memory card or panel in a workspace, no Memory section on project pages,
  nothing in Needs you.

## 9. Migration

The workspace notebook becomes the workspace store: notes become lines in `/MEMORY.md`,
newest first, each keeping its author and date as metadata, and the notebook tools are
removed in the same release (the agent's prompt and tools change together, so nothing
calls them). The Notebook card and panel are gone.

## 10. Phases

| Phase | Ships |
|---|---|
| M1 | Stores (doc + relay), the `memory` tool, injection; the workspace store replaces the notebook; the memory UI (§8) |
| M2 | You and Project stores for sessions; Settings › Memory and the project Memory section; pending writes for tainted runs |
| M3 | `search_history` for sessions and workspaces |
| M4 | Consolidation, workspace first, then projects |
| M5 | Agent-role stores (`memory:` on subagent profiles) |

## 11. Decisions

1. **Storage:** one Loro doc per store over the chat2 relay.
2. **Workspaces and projects:** a workspace reads a project's base memory and never writes
   it; it keeps what it learns about a project in its own store, one file per project, which
   the project's sessions never see.
3. **Consolidation:** on by default, nightly, skipping stores with no new activity.
4. **Your text:** agents may edit it; every change is logged and undoable.
5. **Untrusted writes:** saved and marked, never asked about; checked first by the next
   pass. After another workspace's answer, memory is read-only for the run. (Earlier: held
   as pending with a card in the chat; that interrupted too often, since most runs touch
   the web or an MCP tool.)

## 12. As built

- **Engine** (`crates/engine/src/memory*`). A store's id is its room id: `mem-u-<user key>`
  (a hash of org and user), `mem-p-<space>`, `mem-w-<workspace>`, `mem-r-…` for roles; its
  archive's is the same with `-archive` (a doc and room of its own, opened only once the row
  says it holds notes). Its
  doc uses root containers only (`memoryFiles` for metadata, one `mem:<path>` text per file,
  `memoryPending`, `memoryChanges`, `memoryMeta`), so two devices that create the same file
  merge its text instead of keeping one side. Writes are serialized per store; a device
  opening a store for the first time waits briefly for its room to catch up before writing.
  Each change logs its author, a one-line summary, the text before (clipped) and the doc
  version before it, so Undo restores exactly; the log keeps 300 entries.
  A run's `view` of a file, or a `search` that returns it, marks the file read
  (`memoryReads`: path → time, at most once an hour per file, one commit per store per call;
  `MemoryFile.lastReadAt`). It is no change: no log entry, no new `updatedAt`, no pass
  trigger, and the prompt never shows file metadata. Consolidation passes' reads don't count.
- **Who sees what** is resolved per call from the chat row (`memory/access.rs`), like the
  workspace tools: sessions `/you` and `/project`; subagents also `/role` when their profile
  says `memory: user|project`; workspace threads `/you`, `/workspace` and read-only
  `/projects/<name>` (a write there is refused with a pointer to
  `/workspace/projects/<name>.md`); a routine thread writes `/workspace` only when its
  routine's `writeNotes` is set; a consolidation pass sees only its store; peer threads
  nothing (no tool, no prompt).
- **Tools**: one Pi extension (`memory.ts`) loaded into every run and switched on by the
  engine (`CYPHER_MEMORY`) when the run has memory; calls go to `MemoryTool` on the agent
  socket. A child subagent with an allowlist gets the three memory tools added.
- **Injection**: the memory section is appended to every run's prompt when it spawns. A
  workspace's read-only project stores appear when they hold something, or, for a work
  thread, when its plan names the project.
- **History**: the search index now holds every session and the workspaces' own threads
  hosted here (never peer threads or passes); who may read which is decided per query.
- **Untrusted content**: a run is tainted by a web fetch or search, an MCP tool call, a
  shell command whose program reads the network (curl, wget, httpie… as the command word,
  not a URL in a pattern), a tool named like it browses or fetches, and, in a workspace, by
  another workspace's answer; the taint lasts until the chat's next run. It crosses
  subagents both ways: a subagent of a tainted session writes marked, and a subagent that
  reads the web marks the sessions above it. The change keeps the reason (`untrusted`);
  a peer answer instead refuses the write. A held write left by an earlier version is
  re-applied, once, to the file as it is then when accepted.
- **Consolidation** runs where its sources live (a project's device, a workspace's host;
  user-level stores on the device that made them). A pass is a hidden chat (`Chat.memory`)
  run unattended with only the memory tools; its token use comes from Pi's session stats.
  "Run now" sets the row's `passRequestedAt`, which the host picks up. A failed pass
  keeps a one-line reason and is retried by itself, 15 minutes after it ended and then an
  hour after that (`MemoryPass.retries`, `retryAt`), then at the next nightly hour; not
  one that ran out its two hours. The next pass reads from where the failed one began
  (`since`). Settings › Memory marks the store's row "last pass failed" and its page says
  why and when it tries again. A write over the target (§2) asks for a reclaim
  (`reclaimRequestedAt`; one at a time, none beside a running pass, at most one an hour):
  a pass marked `reclaim` that reads no conversations, so the next consolidation's window and
  the nightly pass are unchanged; Run now or the nightly pass, when due, answers the request
  instead and is told to end under the target. Any pass on a store over its target first
  folds the change log and moves cold, unlinked notes to the store's archive in engine code
  (no model); a reclaim that brings the store under that way ends there, and only one still
  over has a model shorten the oldest topic files to a budget. The pass row reports each
  step (`reclaimed`), and Undo of the pass takes archived notes back out exactly as they
  were ([Memory reclaim](memory-reclaim.md)). Which writes get the reserve is decided in one
  place (`check_limits`): a consolidation author's (a pass chat) never. Undoing a pass
  (once it has ended) puts back only the files it changed. Before any device has made the
  You store, the user's device with the lowest id runs its pass.
- **Migration**: at start, each workspace host folds its notebook into `/MEMORY.md` under
  "From the notebook" (newest first, source and date per line), once, and drops the rows.
