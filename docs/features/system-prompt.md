# System prompt

Settings → Agents → **System prompt** holds instructions that every Pi chat on
the selected device adds to its system prompt. They are device-scoped, like
Message translation and Context recovery: the device that hosts a chat applies
its own text.

The text is that device's Pi `APPEND_SYSTEM.md`, in its Runtime agent
directory (`~/.cypher/pi-runtime/agent/APPEND_SYSTEM.md` by default; the card
shows the path). Editing the file by hand works too.

- **Save** writes the text, trimmed. Saving it empty removes the file, so no
  empty section is appended. Text over 64 KB is refused: it rides every turn.
- Pi reads the file when a chat's process starts. Saving drops parked
  processes, so each chat uses the new text from its next message; a turn
  already running finishes with the old one.
- It applies on every model. A Claude chat runs on Claude Code's own agent,
  which appends it after Claude Code's own system prompt (it cannot replace
  that one).
- A subagent whose profile has a prompt of its own launches with that prompt
  appended instead, so it does not get this text. One without gets it.
- Cypher's runtime puts its own instructions in the same appended part,
  ahead of this text: how to name files (as inline code, relative to the
  working directory, with an optional `:42-58` line suffix), the form the
  transcript turns into file chips. They are not part of the file and are
  added whether or not it exists; see
  [File references](../../pi-runtime/README.md#file-references).
- The app adds one more block there, from an extension it loads into every
  Pi (`crates/harness/src/pi/chat-rendering.ts`): the chat renders Markdown,
  math and Mermaid, so draw a ```` ```mermaid ```` diagram where one explains
  better than prose; it shows images written as `![caption](path-or-url)`
  (a local file or an https URL); and it renders [artifacts](artifacts.md), pages written
  in an ```` ```html artifact ```` fence. It ships with the app, not the
  Runtime.
- While a chat's [session explainer](artifacts.md#the-session-explainer-explain)
  is on, a second app extension (`crates/harness/src/pi/explain.ts`) adds a
  block after the rest, asking the model to keep that page up to date.
- A project's `.pi/APPEND_SYSTEM.md` is normally not used: Pi loads project
  resources only for trusted projects, and under Cypher it has no way to ask,
  so a project it has no stored trust decision for stays untrusted.
