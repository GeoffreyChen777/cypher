<!--
2026-12-09, branch cypher/fd-burst: the entry below is for the next release
(a 0.4.11 fix). Everything after it in this file is the draft written before
0.4.11, which docs/releases/0.4.11.md superseded; whoever cuts the next
release should drop that part.
-->

## Fixes

- **Cypher starts again when you have hundreds of chats.** 0.4.11 connected
  every chat to the server at startup, and with a few hundred chats the app
  ran out of open files ("Too many open files"): the model list would not
  load and the window could crash. Startup now connects only the chats that
  need it, Cypher keeps at most 64 idle chats connected at once, and it
  allows itself far more open files than before.

<!--
Draft for the release after 0.4.10 (branch cypher/runtime-refactor, docs/design/runtimes.md
§13 phase 4, §15.13, §15.14, and refactor step 4's subagents, §15.15, §15.16). Rename to <version>.md when it is cut, and fill in the versions.
Before it is cut: step 5's live run (docs/design/runtimes.md §15.11, §15.12's and §15.14's
lists), and whether the Claude runtime works on Linux (not tried; every live run so far was
on macOS).

Two ways to ship (§15.14): this text is for phase 4b (the bridge deleted, no switch), the
integration branch's head. The owner may instead ship the 4a point first (integration sha
522e81d4: native by default, the bridge and the "Run Claude models natively" switch kept);
then that release's notes are this text with "You can turn it off for now" back in and the
Runtime/web-search paragraphs left out, and 4b follows in the next release.

Release checklist for 4b (and step 4, which needs the same desktop: a Runtime without
pi-agent-squad on an older desktop leaves Pi chats with no subagents): pi-runtime/release.json
minimumCypherVersion must be the version of the first desktop release that carries 4b (0.4.11 if 4b ships now; raise it if 4a ships as
0.4.11 first), and the Runtime's version must be bumped. Publish order: iOS (build after 51),
then the desktop on every channel, then the Runtime (release.py refuses the Runtime before
the desktop). Between the desktop and the Runtime, an updated desktop says Claude chats need
the Runtime update and checks for it every 30 minutes.
-->

# Cypher <version> — Claude chats run on Claude's own agent

## Claude subscription chats

- **Chats on a Claude subscription model run on Claude Code's own agent**
  instead of going through Pi's Claude bridge. Claude reads, searches and
  edits with its own tools; Cypher's tools, permission control, memory and
  plans work as before. Publishing an Artifact, or deleting one, always
  asks you first, at any permission level.
- **Your existing Claude chats move over by themselves** with their next
  message, and keep their history: the status line says "Continued on
  Claude Code from the earlier conversation". Picking a model that is not
  on your Claude subscription moves the chat to Pi the same way, and
  picking a Claude model again moves it back.
- **What works in them:** Fork and Restart from here, `/compact`, Fast mode
  in the `/` menu, translation of your messages and the replies,
  subagents (Claude and Pi ones side by side; a background subagent's
  result reaches the chat even if it went idle in the meantime), and
  commands started in the background, which keep running until the chat's
  agent closes.
- **They also show in `claude --resume`** on the same Mac: their
  transcripts are kept where Claude Code keeps its own.
- **Web search in Claude chats is Claude's own.** Settings → Providers →
  Claude no longer has a web search fallback: it only served Claude chats on
  Pi's bridge, which is gone. Chats on other models search with their own
  model, as before.
- **Claude chats now get what Pi chats are told about Cypher:** file paths
  in replies become links, diagrams and artifacts render as on Pi, and the
  project's `AGENTS.md` or `CLAUDE.md` (and your agent folder's) is read, but
  never a parent folder's.
- **Your Settings → Agents → System prompt now reaches every chat:** Claude
  chats too, and chats with memory on, where it was left out before (on Pi
  as well). Only a subagent's or a bot's own prompt replaces it.
- **Translation and permission review on a Claude model keep working** in
  chats on other models: they run as a short separate request on your
  Claude subscription.

## Subagents

- **Subagents are part of Cypher on every chat.** Pi chats and Claude chats
  start them with the same tool, as child chats you can open from the
  Subagents panel, with the same profiles (planner, actor, reviewer and
  your own), the same per-run model and effort, the same messages between a
  running subagent and its chat, and the same commands (`/subagents`,
  `/subagent-status`, `/subagent-retry`, `/orchestrate`) in the `/` menu of
  both. `/subagent-config` stays on Pi chats.
- **A background subagent's result is no longer lost** when a Pi chat's
  agent closes while it runs (after a while idle, or a restart): the next
  time the chat runs, the result arrives right after your message. A failed
  background run is reported the same way.
- **Claude chats use subagents only when you ask**, as Pi chats do (and as
  Claude chats did before they moved to Claude's agent), unless you turn on
  `/orchestrate`, which applies from your next message; a subagent never
  starts subagents of its own.
- **Settings → Agents no longer lists pi-agent-squad**: subagents are no
  longer a package you can switch off.

## The `/` menu

- **One `/` menu for every chat.** Pi chats and Claude chats list the same
  commands, in the same groups. A command the chat's agent can't run
  (`/export-html` and `/subagent-config` in Claude chats) is shown greyed
  with the reason, and choosing it sends nothing.
- **`/explain` and `/scripts` work in Claude chats:** the session explainer
  page keeps up with the chat as on Pi, and with Scripts on (the default)
  the agent can run several of Cypher's tools in one script; each tool in a
  script asks for permission exactly as it would on its own.
- **`/permissions` and `/fast` work in every chat:** pick a level or type
  `/permissions full`; `/fast on` and `/fast off` set Fast mode (`/fast`
  alone still switches it).
- **Claude Code's own commands don't run in Claude chats** (`/clear`,
  `/model`, `/context` and the rest change things behind Cypher's back);
  `/compact` does. A message that starts with a path is still sent as text.
- Settings → Commands lists your Pi Runtime's own commands (extensions,
  prompt templates, skills) under "Pi only".

## Goals

- **`/goal` works in every chat, Pi and Claude alike.** Give the chat one
  objective (`/goal Ship the importer`, optionally `--tokens 200k` or
  `--time 2h`) and its agent keeps working on it, turn after turn, until it
  reports the goal done or blocked. The words, limits and prompts are the
  goal extension's you used on Pi.
- **A strip above the composer shows the goal** on the Mac and the iPhone:
  its objective, its state (working, waiting for something, paused at the
  automatic-work limit, blocked, done) and Pause, Resume, Edit and Clear.
- **It never runs over you:** no next step goes while you are typing in the
  chat or while it is asking you something, Stop pauses the goal, and it
  pauses by itself after 25 automatic responses (Settings keep pi-goal's
  limits if you had changed them). It carries on by itself after Cypher
  restarts.
- **A goal you had on Pi's goal extension comes over paused**, with its
  objective and token budget; resume it to continue. The extension itself
  is no longer part of the Pi Runtime.
- Plans can start a session with a goal, which keeps it going until its
  work is done.

## Your own commands

- **Make your own `/commands`** in Settings → Commands → Your commands: a
  name, a description, an argument hint and a prompt with placeholders
  (`$1`, `$@`, `${1:-default}`, as in Pi's prompt templates), for every chat
  or for one project. They run in every chat, Pi and Claude alike, are
  listed under "Your commands" in the `/` menu, and are synced to all your
  devices: the iPhone lists and runs them too. The chat shows what you
  typed; the agent gets the prompt.
- **Import what you already have**: Settings lists the Claude Code commands
  (`~/.claude/commands`, a project's `.claude/commands`), Pi prompt templates
  and Pi skills on this Mac, each with Import. Claude Code's `allowed-tools`,
  `model`, shell (`!`) and file (`@`) lines are left out, and the editor says
  which.

## Questions from the agent

- **`ask_user` is now part of Cypher** on Pi and Claude chats alike, with the
  same questions, options, multi-select, free text and optional comment as
  before, answered here, from the phone or in Needs you. The pi-ask-user
  package is no longer in the Pi Runtime (its `ask-user` skill still is).

## Phone

- **Claude chats work fully on the iPhone:** send, steer, Stop, answer
  questions and Needs you cards, comment, fork and restart. The model chip
  shows the Claude model and its effort.

Ships as one set: Cypher <version> on macOS and Linux runs Claude chats on
Claude's agent, Pi Runtime <runtime version> brings that agent and drops Pi's
Claude bridge, and iOS <version> (<build>) drives these chats from the phone.
**The iPhone build must be out first**: build 51 and older show a chat that
moved to Claude's agent as read-only, with no way to send, stop or answer,
and nothing holds a desktop back while a phone is on an old build. **Then
the desktop, then the Runtime:** the new Runtime needs Cypher <version>
(older desktops keep Pi Runtime 1.5.2.6 and its bridge). Until it installs,
an updated desktop says Claude chats need the Runtime update, and installs
it by itself as soon as it is out.
