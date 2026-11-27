<!--
Draft for the release after 0.4.10 (branch cypher/runtime-refactor, docs/design/runtimes.md
§13 phase 4, §15.13). Rename to <version>.md when it is cut, and fill in the versions.
Before it is cut: step 5's live run (docs/design/runtimes.md §15.11, §15.12's list), the
§11 deletions and what they mean for the switch (§15.13 "Not done here"), and whether the
Claude runtime works on Linux (not tried; every live run so far was on macOS).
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
- **You can turn it off for now.** Settings → Agents → "Run Claude models
  natively". Off, new Claude chats and those that have not moved yet run on
  Pi again; chats that already moved stay on Claude's agent. The switch
  goes away in a later release.

## Phone

- **Claude chats work fully on the iPhone:** send, steer, Stop, answer
  questions and Needs you cards, comment, fork and restart. The model chip
  shows the Claude model and its effort.

Ships as one set: Pi Runtime <runtime version> brings Claude's agent, Cypher
<version> on macOS and Linux turns it on, and iOS <version> (<build>) drives
these chats from the phone. **The iPhone build must be out first**: build 51
and older show a chat that moved to Claude's agent as read-only, with no way
to send, stop or answer, and nothing holds a desktop back while a phone is on
an old build. A desktop still on Pi Runtime 1.5.2.6 keeps Claude chats on Pi
until the new Runtime installs.
