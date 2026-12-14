# Antigravity (`agy`) as a third Cypher runtime

Status: step 1 of the plan "Antigravity (agy) as a third Cypher runtime over ACP, with Cypher's
permission policy via agy hooks" (2026-12-07/08). Design + probes only; no code yet.
Companion to [runtimes.md](runtimes.md) (Harness trait §2, Claude driver wire §2/§2.1, process
model §3, tool kinds §4, policy service §5, Cypher tools §6, prompt addendum §7, handoff §8) and
[commands.md](commands.md) (one command table, owner decision d-22766745f5).
Vector file: [`protocol/vectors/agy-acp-v1.json`](../../protocol/vectors/agy-acp-v1.json).

Evidence base: four probes against unmodified `agy acp` 1.5.25 (Homebrew cask, owner's free
personal Google sign-in) on 2026-12-07. Probe 1 (`out1`, ~10 turns) and probe 2 (`out2`, 6
turns, workspace `.agents/hooks.json` in a throwaway folder) came before this step; probe 3
(`out3`, 1 turn, this step) installed a Cypher test plugin with a gated hook; probe 4 (`out4`,
2 turns, same plugin) checked a forced read ask and `/compact`. The probe kit is in
`scripts/agy-probe/`. The raw wires are
in the worktree's `target/agy-probe/` (not committed: unscrubbed paths); every frame in the vector
file is a scrubbed copy of a recorded one. "Verified live" below means seen in those wires;
"inferred" says from what.

## 0. Terms of service: the frame every decision sits in

Antigravity Additional Terms clause 6 (rewritten ~2026-12-01) and the FAQ allow running the
**unmodified** agy through its supported interfaces — a third-party UI over ACP (`agy acp`),
calling it as a tool, headless `agy -p` — and configuring it through custom agents, MCP
servers, skills, rules, **hooks, plugins** and prompt extensions. They forbid reading or using
agy's credentials, patching or bypassing agy, using agy as a raw model proxy for another agent
loop, and sharing one person's entitlement with other people. So:

- Cypher is an ACP client UI; agy stays the agent with its own loop and tools. Cypher never
  drives Pi's loop (or any other loop) through agy, never opens
  `~/.gemini/antigravity-cli/antigravity-oauth-token` or the keyring entry, never bundles the
  binary (it uses the owner's install on `PATH`, `/opt/homebrew/bin`, `~/.local/bin`).
- Cypher's permission policy reaches agy only through a **plugin with a PreToolUse hook**
  (a supported customization) and the ACP `session/request_permission` answers.
- Cypher's tools reach agy only as a **stdio MCP server** passed in `session/new`.
- Runs that answer other people (peer `ask_bot` questions into connected workspaces) never
  run on agy (§8 below).
- Google's Python SDK (`google-antigravity`) is out of scope (no Google-account sign-in).

## 1. Decisions

### Q1. Harness id: a new `antigravity` id; old clients degrade to read-only

**Decision:** add `HarnessId::Antigravity` (serde `"antigravity"`). Not a revived retired id,
not a version gate. On top, the host engine must not let an old client's send turn an agy chat
into something else (rule below).

Evidence at the shipped tag `f0bfcebe` (desktop/linux 0.4.11 b1, iOS 0.4.0 b53, Runtime 1.5.2.7):

- Desktop 0.4.11 registry rows: `RawChat.config` is kept as raw JSON "so an unknown future
  harness/config value does not make the entire chat row undecodable" (`crates/doc/src/registry/rows.rs:143-146`
  at `f0bfcebe`); `Chat::from` maps it through `decode_chat_config` (`rows.rs:39`, used at
  `rows.rs:194`), so an unknown harness gives `config: None` and the row still loads. Any row that
  fails to decode is skipped with a warning, not a failed read (`crates/doc/src/registry.rs:976-988`,
  `row_to` at `registry.rs:2280-2289`). No crash, no whole-registry failure.
- `config: None` makes `Chat::is_controllable()` false (`crates/proto/src/entities.rs:339-343` at
  `f0bfcebe`: only `pi` and marked `claude-code` are controllable), so 0.4.11 shows the chat
  read-only, like a legacy chat. That is the right outcome: a 0.4.11 desktop cannot drive agy.
- iOS b53: `ChatConfig.harness` is a `String` (`apps/ios/Cypher/Models/Entities.swift:36`), so any id
  decodes; `isControllable` is `false` for anything but `pi` / native `claude-code`
  (`Entities.swift:121-127`); brand mark nil for unknown ids (`apps/ios/Cypher/Theme/BrandMarks.swift:43`).
  Read-only, no crash.
- Why not revive `codex`/`cursor`/`grok`/`hermes` with a marker (D1's trick): those ids decode on
  old clients and would show the wrong product's name (`retired_harness_name`,
  `crates/engine/src/registry.rs` at the tag) and brand mark; old clients would still treat the
  chat as legacy/read-only, so the trick buys nothing D1 needed (D1 needed Claude chats to be
  drivable everywhere at once; agy chats being read-only on old clients is acceptable).

**Rule for 2b (host engine), because an old client may still send:** on an `antigravity`
chat, the host never hands off or switches runtime because a `Run`'s `RunRequest.harness`/`model`
differ from the chat's config. A 0.4.11 desktop sends `RunRequest.harness`/`model` from its
resolved picker (`crates/ui/src/composer/send.rs:1811-1830` at the tag), which for a
`config: None` chat is its default pick, and today's `runtime_switch`
(`crates/engine/src/session/native.rs:249-269`) reads the request's harness/model to decide a
handoff, so without a rule an old desktop's send would silently move an agy chat to Pi. A
runtime switch away from agy therefore needs the new additive `RunRequest.switchRuntime: true`
that only new clients set; old clients' sends run on agy with the chat's own config. 2b pins this
in a test that feeds the 0.4.11 `Run` shape (as `crates/doc/tests/old_client_decode.rs` does
for Claude).

Inferred, to verify in 2b: `AgentEvent::SessionStarted{harness}` is not stored in the doc —
the doc folder only uses it as a turn boundary (`crates/doc/src/parts.rs:299` at the tag), and
old desktops decode doc parts, not raw events — so the new id never reaches an old decoder
through the transcript. If it is stored, the driver emits it through the doc path as other
events and 2b adds the old-decoder test.

### Q2. Where the hook lives: a Cypher plugin, inert outside Cypher

**Decision:** a Cypher-made agy plugin `cypher-antigravity`, shipped in the Runtime bundle at
`pi-runtime/agy-plugin/` and installed with agy's own `agy plugin install <bundle>/agy-plugin`
when the owner turns Antigravity on (Settings → Providers → Antigravity → "Connect"; Settings → Agents
until 2026-12-13, §10), removed with
`agy plugin uninstall cypher-antigravity` ("Disconnect"). agy copies it to
`~/.gemini/config/plugins/cypher-antigravity/`. Layout (validated with `agy plugin validate --strict`):

```
agy-plugin/
  plugin.json        {"name":"cypher-antigravity","displayName":"Cypher","version":"<bundle>","description":"…inert unless Cypher starts agy…"}
  hooks.json         {"cypher-gate":{"enabled":true,"PreToolUse":[{"matcher":".*","hooks":[{"type":"command","command":"sh ./scripts/gate.sh","timeout":86400}]}]}}
  scripts/gate.sh
```

(`timeout` was 600 up to plugin 1.0.1; 1.0.2 raises it to 24 h because the owner now answers inside the hook, §Q3 layer 1 / N2.)

`gate.sh` (hooks run with the plugin root as cwd, verified probe 3):

```sh
#!/bin/sh
# Inert unless Cypher's agy driver started this agy (env inherited by the hook).
if [ -z "$CYPHER_AGY_SOCKET" ]; then cat >/dev/null; printf '{"decision":"allow"}'; exit 0; fi
exec "$CYPHER_AGY_NODE" "$CYPHER_AGY_HOOK" || printf '{"decision":"deny","reason":"Cypher policy bridge did not start."}'
```

`{"decision":"allow"}` means "defer to the next hook or agy's default policy" (hooks docs), so the
owner's own agy use is unchanged. The bridge (`$CYPHER_AGY_HOOK`, in the Runtime bundle, absolute
paths set by the driver in agy's env) forwards stdin to the driver's per-chat socket and prints
the answer. Keeping the logic in the bundle means the installed plugin rarely changes; the driver
checks `~/.gemini/config/plugins/cypher-antigravity/plugin.json`'s `version` (reading that file
is fine; it is ours, not a credential) and refuses to start a chat if the plugin is missing or
older than the bundle's minimum (`auth`-like frame `plugin: missing|stale`, §5), so a session
never runs without the gate.

Verified live (probe 3): `agy plugin validate`, `agy plugin install <local dir>`, the plugin's
PreToolUse hook fires in `agy acp` for every tool, env gate works, `agy plugin uninstall` removes it.

Rejected: `~/.gemini/config/hooks.json` (editing the owner's global file, merges with their
hooks); a project's `.agents/hooks.json` (writes into user repos); `--agent <name>` (custom
agents are markdown persona files, they carry no hooks — plugins docs); `_meta.antigravity`
(initialize advertises only `tier`, `systemPrompt.append`, `autoReview`; binary strings show
`systemPromptOverride`/`systemPromptSections`, nothing hook- or permission-shaped — inferred,
not probed); `--app-data-dir`/`--cli_dir_name` for a Cypher-private agy config dir (would likely
need a second sign-in, like D2's `CLAUDE_CONFIG_DIR` — not probed, not needed).

### Q3. Fail closed although agy's hooks fail open

Verified live: a hook timeout or non-zero exit is ignored and agy falls back to its default
policy (probe 2, H4/H5). In ACP `default` mode agy's default is (probe 3, hook deferring with
`allow`): **workspace `read_file` runs with no prompt; `write_file` (kind edit), `run_command`
(execute) and client MCP tools ask through `session/request_permission`** (probes 1–3). The
mode's own description says "Ask before edits and commands, per your permission settings".

Verified live (probe 3): the hook's `toolCall.id` **equals** the ACP `toolCallId` of the same
call (`call_3847…`, `call_4497…`, `call_9692…`), and the hook's `conversationId` equals the ACP
`sessionId` (subagent calls carry their own `conversationId` and the parent's
`rootConversationId`, probe 2). So decisions correlate exactly by id; no name/args matching.

Layers, in order:

1. **The hook decides every call.** The bridge asks the driver's socket; the driver runs
   `pi-runtime/policy/` (`decide(tool, input)`) through a new agy host adapter and answers
   `auto_approve` (allowed: skips agy's own prompt), `deny` + reason (reaches the model,
   verified), or `force_ask` (agy then sends `request_permission`, verified for edit, execute
   and — probe 4 — a workspace `read_file` that agy would otherwise run unasked, `kind:
   "read"`). Cypher never answers `allow` (defer) or `ask` (agy's cached grants). The bridge
   prints `deny` itself on any socket/parse error, so the hook only fails open if `sh`/node
   cannot start or it is killed.

   **The owner decides inside the hook (N2, changed 2026-12-10).** Until then an owner question
   was `force_ask` at once, then the owner's answer on agy's `request_permission`. Live (step 4,
   twice) an owner's Deny there ended agy's turn with no model text and no next step. The
   mechanism, from agy's binary: a rejected permission marks the step user-rejected
   (`policyguardian.IsStepUserRejected`, "[PolicyGuardian] Step %d: step was user rejected",
   "User rejected this step for execution.") and agy stops the run; a hook `deny` only fails the
   call ("Tool call denied by pre-tool hook: %s") and the model reads the reason and goes on
   (probe 2). Not re-probed live (no turn spent): the fake agy models it. Now the hook waits for the
   owner (`AgyPolicy.hook` → `ownerDecision`, which awaits the same record `canUseTool` reads)
   and answers `auto_approve`, or `deny` with the library's own reason ("The user denied this
   request.", …, the same words Pi and Claude chats get). So an owner Deny reaches the model as
   any hook deny does, and agy asks nothing more for that call. General, not per tool: every
   decision that opens an owner question goes this way.
   - **Timeouts, fail closed.** agy kills a hook after hooks.json's `timeout` (an int32 of
     seconds, "hook timeout %d is out of int32 range") and then falls back to its own policy. The
     driver reads that timeout from the INSTALLED plugin (`hookBudget`; 600 s when it has no
     hooks.json, i.e. plugin 1.0.1), passes the bridge a deadline 5 % (≤ 5 s) under it
     (`CYPHER_AGY_HOOK_TIMEOUT_MS`), and withdraws the owner's question 10 % (≤ 10 s) under it,
     answering `deny` "the user did not answer within …, so the request was withdrawn". Plugin
     1.0.2 sets 24 h. A hook connection that closes (agy killed the hook, the bridge died)
     withdraws its question; the call stays denied. Interrupt withdraws every question (deny).
   - **Layer 4 is stricter:** a `completed` call must have Cypher's allow (the hook's
     `auto_approve`, or a `request_permission` answered allow); a record alone (a question still
     open when agy killed the hook) is not enough.
   - `MIN_PLUGIN_VERSION` is 1.0.2 (owner decision 2026-12-12, agy round 5): plugin 1.0.1 is
     stale and the driver refuses to start agy with it (a `plugin` frame, `want: "1.0.2"`); Settings
     offers the update (the Rust `plugin_status` compares versions). The 600 s fallback above
     stays only for a plugin folder without a readable hooks.json.
   - Not verified live: that agy 1.5.25 accepts a 24 h hook timeout without another cap, and how
     agy behaves while a hook waits that long (no model call is in flight; inferred harmless).
2. **Every `request_permission` is answered from the decision recorded for that
   `toolCallId`:** recorded allow → allow; a decision still open → it waits for it;
   **no record → reject_once** (runtimes.md §5.2 step 3, same rule). This catches every
   edit, command and MCP call whose hook failed.
3. **The driver pins agy's mode to `default`** (never `accept-edits`, `auto`, `plan`; the mode
   configOption is never offered and `--dangerously-skip-permissions` is never passed), so layer
   2 sees every write/command/MCP call agy would run.
4. **Residual gap, stated plainly:** if the hook process itself fails (not the policy — the
   process), agy runs **workspace reads** (and probably the other read-only tools,
   `list_directory`, `search_files`; not probed) with no prompt, so layer 2 never sees them. Cypher
   cannot prevent that read: the only agy-side setting that makes reads ask,
   `settings.json` `permissions.ask: ["read_file(...)"]`, is global to the owner's agy (and
   `agy acp` has no `--settings`), so it would change the owner's own agy use. What bounds it:
   the driver checks every `tool_call` it receives against the recorded hook decisions; a call
   with **no** record means the gate failed, and the driver at once sends `session/cancel`, emits
   a warning `Notice` ("Antigravity ran read_file without a Cypher decision; the turn was
   stopped"), marks the chat's agy runtime broken until the plugin check passes again, and does not
   resume the turn. Worst case: one in-workspace read whose content reaches the model before the
   cancel lands (cancel takes ~0.5 s, verified). Sensitive files inside the workspace (`.env`)
   are exactly this case; Cypher's existing Pi/Claude policy denies them in the hook, which is
   why layer 1's bridge must be robust (fixed, tiny, no dependencies). Open risk R1.

### Q3a. The tool split (2026-12-11): every agy tool is agy's or Cypher's

Owner decision 2026-12-11 ("就这样，再列一个表"): where Cypher has its own tool, agy's is turned off;
where it has none, agy's runs and the hook decides it as Pi's twin. ONE table,
`AGY_POLICY_TOOLS` in `pi-runtime/agy-driver/policy-host.ts`; the reasons are `AGY_POINTERS`.
`pi-runtime/agy-driver/agy-tools.test.mjs` fails when a tool in the recorded tool list
(`pi-runtime/agy-driver/fixtures/agy-<version>-tools.json`, its `rerecord` note says how) has no row.
A tool with no row still asks the owner every call (fail closed).

**No custom agent / `--agent`.** Step 1 (docs/development/agy-tool-split-probe.md) found a
`tools:` whitelist also hides every client MCP tool (so Cypher's bash, subagent, memory, goal
and request_permission tools would be gone), keeps manage_task/list_resources/read_resource
anyway, and an unknown `--agent` name silently falls back to the default agent. So agy runs its
default agent and the hook turns the built-ins off.

| agy tool (1.5.25) | Owner | Decision | The model is told |
|---|---|---|---|
| read_file, view_file (alias) | agy | as Pi's `read` (path rules, sensitive files) | — |
| write_file, edit_file | agy | as Pi's `write`/`edit`; the conversation's artifact folder `~/.gemini/antigravity-cli/brain/<session>/` is the chat's scratch (`Permissions.addScratch`), so agy's plans/walkthroughs need no card | — |
| generate_image | agy | a write into that artifact folder + a read of each `ImagePaths` entry; no folder known → owner | — |
| search_web | agy | as Pi's `web_search` (tool gate) | — |
| read_url_content | agy | as Pi's `web_fetch` (retired in 1.5.25, kept harmless) | — |
| list_resources, read_resource | agy | `ServerName` = `cypher` → allow; a server this chat passed → Pi's tool gate as `mcp__<server>__<tool>`; any other → owner | — |
| `mcp_<server>_<tool>` | owner's server | Pi's tool gate as `mcp__<server>__<tool>` (unchanged) | — |
| ask_question, update_steps, update_focus, finish | agy | allowed unasked (bookkeeping / the owner's own dialog) | — |
| view_file_outline, view_code_item | agy | as Pi's `read` (not in 1.5.25's registry; harmless) | — |
| run_command, command_status, send_command_input | Cypher | deny | "… Run shell commands with mcp_cypher_bash …" |
| manage_task | Cypher | deny | "… use mcp_cypher_bash with `&` … `kill <pid>` …" |
| invoke_subagent, define_subagent, manage_subagents, send_message, manage_inbox, swarm | Cypher | deny | "… Delegate with mcp_cypher_subagent …" |
| run_workflow | Cypher | deny | "… Run scripts with mcp_cypher_bash; delegate … mcp_cypher_subagent" |
| schedule | Cypher | deny | "… use Cypher's goal tools (mcp_cypher_goal_*); recurring work is a Cypher routine …" |
| ask_permission, ask_custom_permission, list_permissions | Cypher | deny | "… mcp_cypher_request_permission … `escalate`" |
| list_dir, grep_search, find_by_name | Cypher (bash) | deny (retired in 1.5.25 anyway) | "… with mcp_cypher_bash (`ls`, `find`, `rg`)" |
| search_marketplace, list_plugin_accounts | — | deny | "not available in Cypher" |
| browser, browser_subagent | — | deny | "… search_web, or `curl` through mcp_cypher_bash" |
| anything else | ? | the owner, every call | — |

Cypher's tools offered over the driver's MCP server (`cypher`, called `mcp_cypher_<tool>`):
`bash` (Pi's checked bash, NEW: its handler decides as on Pi — same sandbox, cards, "allow for this
chat" grants — and runs each command in a recorded process group, `CYPHER_AGY_PID_FILE`, so a
`cmd &` call returns; groups are reaped on interrupt/close), `request_permission`, `goal_complete`,
`goal_blocked`, `goal_wait`, `subagent` + its messaging tools (a child gets the messaging tools only),
the app's bot tools (workspace bots) and memory/history tools when the engine passes their modules.
The hook allows `mcp_cypher_*`; each handler decides at execution, as on Claude.
The system-prompt append starts with one line naming these replacements (`toolSplitNote`).

### Q4. Shell sandbox: agy's own `--sandbox`, Cypher's policy on top

**Since the tool split (§Q3a) agy runs no shell command of its own**: `run_command` is denied and
every command goes through Cypher's `bash` (Landstrip, the filter proxy, `escalate`, the judge,
the same grants as a Pi chat), run by the driver, outside agy's process. What follows still holds
for agy's own file tools (write_file, edit_file), which agy runs inside its `--sandbox`.

**Decision:** start `agy acp --sandbox` for Cypher sandbox levels `read-only` and
`workspace-write`; without `--sandbox` for full access. Cypher's policy judges every call through
the hook on every level. Verified: the flag exists on `agy acp` (`agy acp --help`). Not verified
live: what the sandbox blocks. agy's own prompt text (binary strings) describes "Standard Sandbox
Mode (BypassSandbox: false): full read/write access to your workspace, artifact and scratch
directories, standard system binaries and /tmp, but no network access and no access to other
files outside the workspace" — inferred to be agy's macOS `sandbox-exec` profile.

- An agy "unsandboxed" request (a `run_command` asking to bypass the sandbox; the arg name is
  probably `BypassSandbox`, inferred from strings) reaches the hook like any call; the policy
  treats it as Cypher's `escalate` (owner ask via `force_ask`, permission kind `escalate`).
- `read-only` cannot be enforced inside agy's sandbox (it allows workspace writes), so on
  `read-only` the policy `force_ask`s every command and denies edits, as Pi's read-only does for
  tools it cannot check.
- What it leaves out versus Landstrip: no per-command network grant (Landstrip's escalate grants
  are rules; agy's sandbox is all-or-nothing per process), reads outside the workspace are
  blocked rather than judged, no Cypher re-check at execution (runtimes.md §5.2 step 4 —
  agy's tools are agy's), and `cmd &` survival (D10) is agy's business.
- Cypher's grants ("Allow for this chat", project rules) stay in Cypher's policy store and are
  answered by the hook (`auto_approve`). They are **not** written as agy permission grants:
  those live in the owner's global `settings.json` and would act outside Cypher.
- `--sandbox` is per process: a level change mid-chat (`level` control frame) restarts agy and
  resumes the session (resume verified in a new process; cost ~1 s, inferred).

### Q5. Models and effort

**Decision:** list models with a short-lived driver (`listModels` control frame: initialize +
`session/new` + `session/close`, no prompt, no quota spent — `session/new` costs no model call,
inferred from `usage_update used:0`), as the old ACP harness did. Cypher model = configOption
`model` value (free tier: only `gemini-4-hydrogen`); effort = configOption `thought_level`:
`low`, `medium`, `high`, `xhigh` ↔ `ReasoningLevel::{Low, Medium, High, XHigh}`; Cypher
`Minimal` → `low`; `Max`, `Ultra` and the legacy levels → `xhigh`. agy's `--effort` also lists
`max` (CLI help) but ACP does not offer it. Picker shows "Antigravity" as its own group.

Verified live (probe 3): `session/set_config_option {configId: "thought_level", value: "low"}`
returns the updated configOptions; `session/set_model {modelId: "gemini-4-hydrogen-low"}`
returns `{}`. Not testable on the free tier: switching base models. The driver applies model and
level through `set_config_option` (model, then thought_level) at start and on `level`.

### Q6. Mapping (full table in §3), steering, cancel, fork, resume, usage, commands

See §3. Commands follow commands.md §2.3's pattern for Claude:

- `/compact` → class 2, agy's own `/compact` (sent as prompt text `/compact <instructions>`).
  Probe 4 sent `/compact` as a prompt: `end_turn` with no message and no tool call, 1141 output
  tokens (a summary, inferred) — but the next `usage_update` showed context `used` RISING
  (10280 → 12954). So agy took it as a command (a plain prompt would have produced a reply), but
  whether it compacted is **not settled**; 2a's live check repeats it on a longer session and
  looks at the following turn's `used`.
- `/goal` → class 1, Cypher's engine goal (commands.md §3). agy's own `goal` is never run (it would
  shadow Cypher's).
- `/fast` → class 3 on agy ("Fast mode is for Claude chats"); `/explain`, `/scripts` → class 3
  until ported; `/permissions`, `/orchestrate`, `/subagents*`, `/memory`, custom commands → class 1
  as on Claude; `/export-html`, `/subagent-config` → class 3.
- agy-only commands (`schedule`, `browser`, `plan`, `grill-me`, `learn`, `agy-customizations`,
  `antigravity-guide`, `run-workflow`, … from `available_commands_update`) are hidden from every
  `/` menu and refused when typed: start config `nativeCommands: ["compact"]`; the driver answers
  a prompt whose first token is `/x` with `x` in agy's command list and not in `nativeCommands`
  with "`/schedule` is an Antigravity command Cypher doesn't run" (warning Notice), sending
  nothing. Why: they change state behind Cypher (schedule runs turns later, plan/goal switch
  agy's modes, browser opens agy's browser agent).

### Q7. Sign-in

- **Detect:** Rust looks for `agy` on `PATH`, then `/opt/homebrew/bin/agy`, `~/.local/bin/agy`;
  version from `agy --version` (prints `1.5.25`; tested version 1.5.25; refuse below a minimum
  the driver states in `ready`). Homebrew's wrapper sets `AGY_CLI_DISABLE_AUTO_UPDATE=true`.
- **Signed-in check without tokens:** run the `listModels` driver: `session/new` succeeds →
  signed in (and gives the tier, `_meta.antigravity.tier`); fails with ACP auth-required →
  `auth {state: "signedOut", methods}`. `initialize`'s `authMethods` are listed even when signed
  in (verified), so they are not a signal. Not verified: the exact error of `session/new` when
  signed out (we did not sign out the owner) — 2a's fake agent uses ACP's standard
  `-32000 Authentication required`; the live check (step 6) must confirm on a signed-out profile
  only if the owner agrees. `agy usage` ("Show account quota usage") is a candidate quota display
  (not run).
- **Sign in:** desktop Settings → Providers → Antigravity → "Sign in" opens a terminal running
  `agy acp --login` ("Log in with Google interactively, then exit (ACP terminal auth)", from
  `agy acp --help`), then re-runs the check. ACP `authenticate {methodId}` is the fallback for
  hosts with no terminal (headless Linux): the driver calls it and agy opens the browser itself.
  Cypher never sees a credential. `initialize` in this probe listed `oauth-personal`,
  `oauth-business`, `gemini-api-key`, `agent-platform` — **no `terminal-login`** (the brief said
  it was offered; it is not in 1.5.25's list; `--login` is the terminal path).
- **Sign out:** `initialize` advertises `auth.logout`; "Sign out" sends ACP `logout` through
  the probe driver. The phone shows sign-in state read-only ("Sign in on the desktop").

### Q8. Entitlement guard: peer questions never run on agy

Two independent checks:

1. **Engine routing (2b):** a run whose origin is another person — a peer `ask_bot` question into
   one of the owner's connected workspaces, or any bot run answering a non-owner — is routed to
   the bot's non-agy runtime; if the workspace's configured runtime is agy, the engine runs the
   answer on Pi with the owner's default Pi model, or refuses with "This workspace's agent runs
   on Antigravity, which answers only its owner" when no Pi model exists. The decision lives in
   one function (`route_peer_run`) with a unit test per origin.
2. **Driver refusal (2a):** start config carries `peerRun` (Rust sets it from the run's origin);
   `peerRun: true` → the driver emits `error` + `done {errored}` before spawning agy. Belt and
   braces: a routing bug cannot reach agy.

Workspace runs for the owner themself (their own workspace chat, topics, routines) may run on
agy: that is the owner using their own entitlement.

## 2. Process model

```mermaid
sequenceDiagram
  participant Eng as engine (Rust, crates/harness/src/agy)
  participant Drv as agy driver (Node, per chat)
  participant Agy as agy acp (owner's install)
  participant Hook as plugin hook (gate.sh → bridge)
  participant Mcp as Cypher MCP (stdio bridge)
  Eng->>Drv: spawn, start {config}, send {uuid, text}
  Drv->>Agy: initialize, session/new|resume|fork {mcpServers:[cypher], _meta.antigravity.systemPrompt.append}
  Drv->>Agy: set_config_option model, thought_level; session/prompt
  Agy-->>Drv: session/update (thought, message, tool_call …)
  Drv-->>Eng: event lines (TextDelta, ToolCall …)
  Agy->>Hook: PreToolUse {toolCall{id,name,args}, conversationId}
  Hook->>Drv: socket: decide(id, tool, args)
  Drv-->>Eng: policyAsk → request_input (owner, any device), while the hook waits (N2)
  Eng-->>Drv: answer
  Drv-->>Hook: auto_approve | deny + reason
  Agy->>Drv: session/request_permission (only when the hook failed: agy's default)
  Drv-->>Agy: reject_once (no recorded allow)
  Agy->>Mcp: tools/call (Cypher tool)
  Mcp->>Drv: socket: run tool (progress side channel)
  Drv-->>Eng: ToolProgress
  Agy-->>Drv: tool_call_update, usage_update, prompt reply {stopReason, usage}
  Drv-->>Eng: ToolResult, ContextUsage, Usage, Done
```

- One driver per chat, parked between turns, reaped after `SESSION_IDLE` like Claude (D9); the
  next send starts a new driver that `session/resume`s by id (verified in a new process).
- One `agy acp` child per driver (not `--process-per-session`), so the per-chat env
  (`CYPHER_AGY_SOCKET`, `CYPHER_AGY_HOOK`, `CYPHER_AGY_NODE`, `CYPHER_CHAT_ID`, …) reaches the
  hook. The socket is a Unix socket in the chat's private run dir (0700); the bridge also checks
  `conversationId`/`rootConversationId` against the session ids the driver created, so a stray
  agy process with an inherited env cannot use it.
- The Cypher MCP server is a **stdio bridge** (`pi-runtime/agy-driver/mcp-bridge.mjs`) agy spawns;
  it proxies `tools/list`/`tools/call` to the same socket, so the tools run in-process in the
  driver (one policy, one tool module, runtimes.md §6.1). Client MCP tools ask permission every
  time in agy's default policy; the hook answers `auto_approve` for Cypher's own tools after policy.
- Owner MCP servers (the chat's `mcpServers`) are passed in `session/new` too (array form, env
  as `[{name, value}]`, verified).

### Cypher's tools on agy (N5, 2026-12-10)

The driver's Cypher MCP server (`mcp_cypher_<tool>`) now offers the **shared `subagent` tool** and
its messaging tools (`send_message`, `reply_message`), the one definition in `tools/subagent.ts` that
Pi's extension and the Claude driver use, through `agy-driver/subagents.ts` (agy's host wiring).
A call starts a Cypher child chat over the engine's socket (`StartSubagent`, then the child's
journal), as on Claude. **No Rust change was needed:** the agy spawn (`crates/harness/src/agy.rs`)
already sets `CYPHER_ENGINE_SOCKET`, `CYPHER_CHAT_ID` and, through `pi::apply_profile_env`,
`CYPHER_ENGINE_CLIENT_MODULE` and the profile env (`PI_SUBAGENT_ROLE` for a child), the same
variables the Claude spawn sets; the engine serves `StartSubagent` for any parent chat id (not
exercised end to end on a real engine in this step: the test uses a fake engine). The driver
gained `deliver(text)` (a background result or a child's message as a prompt of its own, a
steer when a turn is open). agy's own `invoke_subagent`/`send_message` stay denied by the hook (R5).

Differences from Claude, on purpose or open:
- no parent model is passed to `StartSubagent` (agy's model is not one a child can run on): a
  child runs on its profile's model, else the engine's default;
- the background outbox is in the driver's memory (no sidecar file on agy): a background result
  that lands after the driver closed is not re-delivered on resume (open);
- `/orchestrate`, `/subagents*` and the delegation prompt section are not wired on agy (open).

| Cypher tool | Pi | Claude | agy | why not on agy |
|---|---|---|---|---|
| read, write, edit, ls, find, grep, bash | yes | yes (`mcp__cypher__*`) | no | agy's own tools run them, decided by the hook as their Pi twins |
| request_permission | yes | yes | yes | |
| ask_user | yes | yes | no | agy's `ask_question` is the dialog (elicitation → policyAsk) |
| goal_complete / goal_blocked / goal_wait | yes | yes | yes | |
| subagent, send_message, reply_message | yes | yes | **yes (N5)** | (a child: messaging only, everywhere) |
| bot tools, memory tools (app modules) | yes | yes | yes | |
| codemode (scripts) | Pi's | yes | no | it runs Cypher's checked file/shell tools in its own sandbox; on agy those tools are agy's, so a script would bypass agy's loop and the hook. Not added |
| web search / fetch | pi-web-search | CC's WebSearch/WebFetch | agy's `search_web`/`read_url_content` | agy's own, gated as Pi's web tools |

## 3. Mapping table

| ACP (agy → driver) | Driver line (→ Rust) | Notes / evidence |
|---|---|---|
| `initialize` reply | `ready {wire, driver, runtime:"agy", agy, acp}` | verified fields; refuse protocolVersion ≠ 1 |
| `session/new` / `resume` / `fork` reply | `event sessionStarted {harness:"antigravity", model, tools:[], cwd, sessionId}` | sessionId stored as `harness_session_id`; fork = `session/fork` (verified, new id, history kept) |
| auth-required error on new/resume | `auth {state:"signedOut", methods}` | inferred error code (§Q7) |
| `available_commands_update` | `event availableCommands` filtered to `nativeCommands` ∩ table | verified list |
| `agent_thought_chunk` | `event reasoningDelta` | verified |
| `agent_message_chunk` | `event textDelta` | verified; agy links files as `file://` markdown links |
| first `tool_call` per `toolCallId` | `event toolCall {id: toolCallId, call}` (tool kinds table in the vector file) | later `pending`/`in_progress` churn dropped; `ask_question` not shown |
| first `tool_call` of `update_steps` (agy's step checklist) | `event toolCall {id: "acp-plan", call: {kind:"todo", items}}` | the live plan, as Claude's TodoWrite: one row the engine refreshes in place; its completed/failed `tool_call_update` becomes `toolResult {id: "acp-plan", output: null}`, which only resolves that row (as the mock harness's plan; Claude's driver drops TodoWrite's result, which by the code leaves that row unresolved; not seen on Claude); the policy allows it unasked. Table `AGY_PLAN_TOOLS` / `AGY_STEP_STATUS` (`tool-kinds.ts`); recorded 2026-12-11 (`protocol/vectors/agy-update-steps-v1.json`, `docs/development/agy-update-steps.md`) |
| `plan` (ACP's own plan update) | — | agy 1.5.25 never sent one in the recording; the tool is the plan's one source |
| `tool_call_update` `completed` | `event toolResult {id, isError:false, output, diff?, permission}` | output from `rawOutput.output` (`exit_code`) for commands, `content[].text` otherwise; diff from `content[type=diff]`; permission from the hook record |
| `tool_call_update` `failed` | `event toolResult {isError:true}` | hook deny reason with agy's prefix stripped |
| `usage_update {used,size}` | `event contextUsage {used,size}` | after every model call; `used:0` dropped |
| `session_info_update {title}` | — | Cypher titles chats itself |
| `config_option_update {configOptions}` | — | echo of the driver's own `set_config_option`/`set_model` (probe 4) |
| `session/request_permission` | answered from the hook's record (the owner was asked inside the hook, N2) | options only `allow`/`deny`; no record → deny; agy ends its turn on a reject |
| `elicitation/create` (ask_question) | `policyAsk` without `permission` → `answer` → `{action:"accept", content:{qN:const}}` | verified schema; multi-select not recorded |
| prompt reply `end_turn` (no steer in flight) | `event usage` + `event done {completed, result}` | usage.input = inputTokens + cachedReadTokens; output includes thought (inferred) |
| prompt reply `end_turn` of the prompt a steer interrupted | `event usage` now; `event steered` at agy's next model call (below) | verified: resolves ~11 ms after the 2nd `session/prompt`, before its tool ends — and before the model call in progress ends (N1) |
| first output of agy's next model call after a steer (a message/thought chunk, or a non-zero `usage_update` of a call that streamed nothing); else the turn's end | `event steered` in front of it | N1 fix, see "Steering boundary" below |
| prompt reply `cancelled` | `event done {interrupted}` | verified ~0.5 s after `session/cancel` |
| prompt error / agy exit | `event error` + `event done {errored}` | next send resumes by id |
| `tool_call` with no hook record | `session/cancel` + `event notice warning` | §Q3 layer 4 |

**Steering boundary (N1, fixed 2026-12-10).** agy answers the interrupted prompt `end_turn` at once,
but the model call in progress streams on to its end, and agy reads the queued steer at its NEXT
model call (out1 turn 6/7; live in step 4: "40. There" | steer | "are around 300 species…"). A model
call on the wire is `[thought][message chunks]`, then a non-zero `usage_update`, then its tool calls
(out1). So the mapper (`mapper.ts`, `steers`) records, per steer, whether a model call was streaming
when the steer left (`modelBusy`): if so it waits for that call's `usage_update`; then the first
chunk, or a `usage_update` of a call that streamed nothing, is the boundary and gets `steered` in
front of it. Tool calls of the ended call stay in the first answer. A turn that ends with no later
model call gets its `steered` just before `done` (the engine retires the steer's ledger entry on
it); a cancelled interrupted prompt drops its steer, as before. The engine writes the steer's user
entry when it arrives and keeps folding into the open assistant entry until `Steered`, so the
first answer's tail now stays before the steer bubble on both clients (read, not seen on screen).
The fake agy (`fake-agy.mjs`) now streams across a steer the same way.

Control frames (engine → driver), same as Claude's: `start {config}`, `send {uuid, text,
attachments}` (parked → new `session/prompt`; mid-turn → a second `session/prompt` = steer),
`interrupt` (→ `session/cancel`), `answer`, `level` (thought_level via `set_config_option`;
sandbox change → restart + resume), `close` (→ `session/close`, then end agy). New: `listModels`.
Images: `send.attachments` images → ACP `image` content blocks (promptCapabilities.image true,
not probed).

Usage accounting: agy's prompt `usage` is per turn and **cumulative within a turn across model
calls** is not settled (out1 turn 2: input 4805 + cachedRead 18141 for two model calls, so the
reply sums them — inferred). Each fresh session spends ~10.8k input tokens on agy's own prompt.

## 4. The wire: exact additions (wire 1.1, additive to `agent-events-v1.json`)

All lines are the Claude driver's (`protocol/vectors/agent-events-v1.json`) unless listed:

| Frame | Direction | Fields | Rust handling |
|---|---|---|---|
| `ready` | out | `+runtime: "agy"`, `+agy: string`, `+acp: number`; `sdk`/`cli` absent | all but `type`,`wire`,`driver` optional |
| `start.config` | in | `+agyPath`, `+forkFrom: string\|null`, `+peerRun: bool`, `+nativeCommands: string[]` | Claude-only keys ignored by agy driver |
| `listModels {cwd}` | in | — | sent to a short-lived driver |
| `agyModels {models:[{id,name,levels}], current:{model,level}, tier}` | out | — | answers `listModels`; feeds the model catalogue |
| `auth {state:"signedOut"\|"signedIn", methods: string[]}` | out | — | → `HarnessError::NeedsSignIn` / sign-in state |
| `plugin {state:"missing"\|"stale", want: string}` | out | — | → Notice "Reconnect Antigravity in Settings" + `done {errored}` |
| `signIn {method}` / `signOut` | in | — | ACP `authenticate` / `logout` through the short-lived driver |

No new `AgentEvent` variant and no new `ToolCall` kind: agy tools without an existing kind ride
`Unknown {name, input}` (shipped desktops decode the tool part strictly, runtimes.md §9).
`HarnessId::Antigravity` is the only proto addition (plus `RunRequest.switchRuntime`, additive,
`skip_serializing_if` false).

## 5. Build split (parallel in this worktree; each side touches only its own files)

### Step 2a — Node driver (`pi-runtime/` only)

Owns: `pi-runtime/agy-driver/` (new: `main.mjs`, `driver.ts`, `acp-client.ts`, `mapper.ts`,
`hook-bridge.mjs`, `mcp-bridge.mjs`, `policy-host.ts` (the agy host adapter for
`pi-runtime/policy/`), `tool-kinds.ts`, `fake-agy.mjs` for tests, `README.md`, tests),
`pi-runtime/agy-plugin/` (plugin.json, hooks.json, scripts/gate.sh), additions to
`pi-runtime/policy/` (agy tool vocabulary in the adapter only), `pi-runtime/release.json` bump,
`protocol/vectors/tool-kinds-v1.json` (rows with `"runtime": "agy"` from the vector file's
`toolKinds`), `protocol/vectors/policy-calls-v1.json` (agy column: `pairs` gain
`"agy": "run_command" | "read_file" | "write_file" | "mcp_cypher_<tool>"`, cases gain an `agy`
form where the tool exists — or, if that file's shape resists a third column, a sibling
`protocol/vectors/policy-calls-agy-v1.json` with the same cases re-keyed; 2a decides and says so).
Tests run against `protocol/vectors/agy-acp-v1.json` (every `updates`/`requests`/`turns` case
through the mapper with a fake agy replaying `acp`; every `hook` case through bridge → policy),
`agent-events-v1.json` (shared frames), `tool-kinds-v1.json`, `policy-calls-v1.json`,
`commands-v1.json`, `slash-commands-v1.json`.

### Step 2b — Rust harness, engine, proto (`crates/` except `crates/ui/`)

Owns: `crates/proto/src/agent.rs` (`HarnessId::Antigravity`, `RunRequest.switchRuntime`),
`crates/proto/src/entities.rs` (`is_controllable`/`is_forkable`/`is_compactable` for
antigravity; vector `chat-controls-v1.json` rows), `crates/harness/src/agy/` (new: spawn,
StderrTail, SIGTERM→SIGKILL, wire decode incl. the additions above, `listModels` client,
detection + version), `crates/engine/` (registry slot, routing incl. `route_peer_run` (§Q8),
the `switchRuntime` rule (§Q1), model catalogue group, sign-in RPCs), the old-client decode tests
(`crates/proto/tests/`, `crates/doc/tests/`). Tests decode every `lines` entry of
`agy-acp-v1.json`, plus `agent-events-v1.json`, `chat-controls-v1.json`, `commands-v1.json`.
2b does not touch `pi-runtime/`; 2a does not touch `crates/`. Shared files: none (the vector file
is frozen by this step; changes go through a one-line note in this doc's §7 and both re-run).

### Step 3a — desktop (`crates/ui/`)

Owns: `crates/ui/` only. Picker group "Antigravity" (models × levels from `agyModels`), Settings
→ Agents → Antigravity (detected version, Connect/Disconnect = plugin install/uninstall,
Sign in (terminal `agy acp --login`)/Sign out, tier), brand mark, slash menu classes per
`commands-v1.json`, the permission card unchanged (`policyAsk` is the same shape). Vectors:
`chat-controls-v1.json`, `commands-v1.json`, `slash-commands-v1.json`, `permission-card-v1.json`.

### Step 3b — iOS (`apps/ios/`)

Owns: `apps/ios/` only. `isControllable` etc. for `antigravity` (shared vector
`chat-controls-v1.json`), model picker rows, brand mark, read-only sign-in state ("Sign in on the
desktop"). Vectors as 3a.

## 6. Open risks

- **R1** (§Q3 layer 4): a failed hook process lets one workspace read run before the driver's
  cancel. Mitigation is detection, not prevention.
- **R2** agy updates: behaviour here is 1.5.25's; the Homebrew wrapper disables auto-update but
  other installs may update under us. The driver states a tested range in `ready` and warns
  outside it; ACP changes are absorbed in the driver.
- **R3** Old clients' sends on agy chats (§Q1 rule) — must be pinned by 2b's test against
  `f0bfcebe`'s send path.
- **R4** Read-only tools besides `read_file` (names from strings: `list_directory`,
  `search_files`, `view_file`, `read_url_content`, `search_web`) — args not recorded; they decode
  as `Unknown` until a probe records them; the policy must treat an unknown agy tool as `force_ask`.
- **R5** agy's own subagents (`invoke_subagent`, `send_message`) — the hook denies
  `invoke_subagent` ("use the subagent tool") so subagents are Cypher child chats (runtimes.md
  §6.4); hooks do fire inside agy subagents (verified), so a missed deny is still gated.
- **R6** Free quota is weekly; each new session costs ~10.8k input tokens. Resume (not new) on
  every send keeps that to once per chat.
- **R7** `set_model` across base models and multi-select elicitation are untested (free tier,
  not recorded).
- **R8** Signed-out error shape unverified (§Q7).

## 7. Changes to the owner's `~/.gemini` during this step

| Change | When | Undo |
|---|---|---|
| Installed plugin `cypher-agy-probe` (one gated PreToolUse hook) to `~/.gemini/config/plugins/cypher-agy-probe/` | probe 3 (2026-12-07 ~23:55 UTC) and again for probe 4 (2026-12-08 ~00:02 UTC) | **already undone** both times: `agy plugin uninstall cypher-agy-probe` (run; `agy plugin list` → "No plugins installed.") |
| agy's own conversation records for the probe sessions (agy writes them for every session, under `~/.gemini/antigravity-cli/`) | probes 1–3 | agy's own `agy conversations clean` (not run; they are ordinary agy history and also show in `session/list`) |

Quota spent in this step: 3 live turns (probe 3: 1 turn, 41,651 total tokens; probe 4: 2 turns,
20,410 + 12,954), ~75k tokens counting cached reads, thought level low, free model only; no
credits, no paid model. No token or keyring entry was opened. Probes 1–2's workspace `.agents/hooks.json` lived in a
throwaway scratch folder, not in `~/.gemini` or any repo.

## 8. Facts in the step brief that did not hold (or were only partly right)

- "Workspace reads/writes run with NO prompt" when the hook fails: **writes do prompt** in ACP
  `default` mode (probe 1 with no hook at all, probe 3 with a deferring hook); only reads run
  unprompted. That narrows the residual gap to reads, and the hook can make reads ask
  (`force_ask`, probe 4), so the gap exists only when the hook process itself fails.
- "ACP authenticate ids: … terminal-login": 1.5.25's `initialize` lists only `oauth-personal`,
  `oauth-business`, `gemini-api-key`, `agent-platform`. The terminal path is `agy acp --login`.
- "`agy acp` has NO --settings flag": correct, but `agy acp` does have `--sandbox`, `--agent`,
  `--add-dir`, `--app-data-dir`, `--process-per-session`, `--disable-telemetry` (help text).
- Hooks docs add two decisions the brief did not list: `ask` and `deny_unless_prior_grant`; and
  the plugin hook runs with the plugin root as cwd (variables like `${PLUGIN_ROOT}` are for MCP
  config only).

## 9. Deviations in step 2b (Rust), and what 2a must know

- **`switchRuntime` rides `RunRequest.modelOptions["switchRuntime"]: true`**
  (`cypher_proto::SWITCH_RUNTIME_OPTION`), not a new `RunRequest` field: `RunRequest` has no
  `Default` and `crates/ui` builds it literally, so a field would break the UI crate 2b does not own.
  Old clients never set it; old hosts ignore it; the host strips it (`take_switch_runtime`) before
  the options reach a chat's config or a harness.
- **Antigravity is not in `ListHarnesses`** (its slot is hidden like Claude's): shipped clients
  decode `HarnessDescriptor.id` strictly, so an unknown id would fail their whole catalog. Its
  enablement is a separate `harness-prefs.json` key `antigravity` (off by default) behind new RPCs
  (`GetAntigravityStatus`, `SetAntigravityEnabled`, `Connect/DisconnectAntigravity`,
  `AntigravitySignIn`, `AntigravitySignOut`), not `SetHarnessEnabled`.
- **Fork and rewind of agy chats** (`chat-controls-v1.json`: `fork: true`): agy's `session/fork`
  has no cut point, so a fork after the newest answer forks the source's agy session (engine
  `pendingFork` → harness `forkFrom` → driver `session/fork`), and a fork from any earlier message,
  like every rewind, starts a fresh agy session whose first prompt carries the kept transcript as a
  brief (`pendingHandoff {to: antigravity, from: antigravity, since: 0}`, the §8 mechanism; the
  chat's notice then reads "Continued on Antigravity from the earlier conversation"). The source
  of a fork stays parked; a rewound chat's parked driver is ended.
- **`effort` is mapped in Rust**: `start.config.reasoning` is agy's `thought_level` value
  (`low|medium|high|xhigh`), not Cypher's level word.
- **Vector bug for 2a (`agy-acp-v1.json` `requests`)**: two `policyAsk` rows carry
  `permission.kind` `"write"` and `"read"`, which `cypher_proto::PermissionPromptKind`
  (`escalate|access|network|tool`) and every shipped client reject, so Rust turns such an ask into
  a protocol error and the owner never sees it. The driver must send `access` for file asks
  (`crates/harness/tests/agy.rs` `the_vectors_write_and_read_kinds_are_not_permission_kinds` pins
  this; the replay test maps them to `access`).
- **Probe driver frames**: a `listModels`/`signIn`/`signOut` driver gets no `start`; Rust adds
  `agyPath` to the control frame and sets `CYPHER_AGY_PATH` in its env. Answers: `agyModels`,
  `auth`, or `plugin`; an `event error` is taken as the probe's failure.
- **Peer runs** are refused three times: the engine routes them to Pi (`route_peer_run`), the
  harness refuses `BotOrigin::Peer` before spawning (`PEER_REFUSED`), and `peerRun` stays false in
  every start frame that reaches the driver.
- **Command table**: `Runtime::Agy` is a column of the engine's table and of `commands-v1.json`
  (every row's `runtimes.agy`, and the listing `table, Antigravity` = the host's `ListCommands
  {harness: "antigravity", table: 1}` reply; engine `it` `turns::commands_table` checks both).
  Class 3 rows are answered by the engine when typed. `/goal` is class 1 (engine) as on Claude,
  answered "Needs a newer Pi Runtime" when the Runtime has no goal tools.

## 10. Antigravity is a provider (2026-12-13)

Owner, looking at a fresh dev app: "antigravity 不应该是个 provider 么？". Antigravity moved from
Settings → Agents to Settings → Providers (`crates/ui/src/settings/providers/rows.rs`
`antigravity_group`, dialog in `providers/dialogs.rs`, body and rules in
`crates/ui/src/settings/antigravity.rs`); Agents keeps the Pi Runtime and its device settings.

- **The row** sits with the subscription sign-ins (after Claude, ChatGPT, Devin): "Antigravity",
  a Beta mark, a status pill (`row_status`: the first step missing — Not installed, Update needed,
  Needs Runtime update, Not connected, Reconnect needed, Needs sign-in, Connected, Signed in) and a
  caption (`row_detail`: "Antigravity · Google AI Ultra" once a signed-in probe named the tier,
  else "Antigravity app"). Manage opens the dialog: App, Cypher plugin, Account, Permission control.
  The row is hidden while the status loads and on a host without `GetAntigravityStatus`.
- **No separate on/off.** Connect is the opt-in: it turns Antigravity on for the device
  (`SetAntigravityEnabled {enabled: true}`, when off) and installs Cypher's plugin
  (`ConnectAntigravity`, when not connected); Disconnect removes the plugin and turns it off. The
  engine's `harness-prefs.json` `antigravity` flag and every RPC are unchanged — only the
  desktop's buttons drive them. Why the flag stays but the switch goes: the flag is what keeps
  Cypher from spawning agy, listing its models or offering it in the picker until the owner opts
  in (§9), and that still matters; but a separate switch only added two useless states — "on but
  not connected" (no chat can start without the plugin, the driver refuses) and "connected but
  off" (the plugin is inert outside Cypher, §Q2, so Disconnect is the way to put it away).
  While off the dialog's plugin row reads "Not connected" whatever plugin agy has.
- **Shared rule**: `protocol/vectors/agy-status-lines-v1.json` gained `row`, `rowDetail` and
  `connection`, checked by cypher-ui `agy_status_line_vectors` and iOS
  `AntigravitySettingsTests.testTheSharedCases`.
- **iOS**: the account menu's "Antigravity" entry became "Providers" (read-only, per device), with
  the Antigravity row leading to the read-only detail. The phone had no Providers list before;
  this one lists only Antigravity (the phone shows no Pi provider state today).
- **Copy**: the host's texts (`AGY_NEEDS_SIGN_IN`, `AGY_RECONNECT`, `AGY_NOT_INSTALLED`, engine
  `AGY_OFF`) now name Settings → Providers → Antigravity. Their opening words are unchanged, so
  a phone matching them by prefix reads an old host's and a new host's texts the same.
