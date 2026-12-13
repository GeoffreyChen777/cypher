# Claude Agent SDK 0.3.346 and the Artifacts tools

Branch `cypher/claude-sdk-artifacts`, from `cypher/runtime-upgrade` @ `60b2690d` (Pi 1.10.0,
Landstrip 0.23.1, Runtime 1.10.0.1). Commit only, 2026-12-12.

> **Updated by step 2 (`cypher/claude-sdk-artifacts-2`, owner's answers of 12 Dec):**
> `declare_capabilities` is now **off**, so **24 allowed, 18 off**. The tool table and counts below
> are updated; the gates and live check in §6–§7 are this step's (25/17) and stay as recorded.
> Step 2's changes, gates and live check: `docs/development/claude-sdk-artifacts-2.md`.

## Result in one paragraph

The Agent SDK is at **0.3.346** (CLI 2.1.346), and a signed-in Claude-runtime chat **starts,
answers and makes an artifact** (seen live). Owner decision of 12 Dec: only the Artifacts tools that
an old `Artifact` call could stand for are allowed. Of the 42 tools the `claude-artifacts` server
lists, **25 are allowed** and **17 are off**: comments, the database, watch/unwatch, and
`authorize_upload`. The off tools are removed from the model's tool list with `disallowedTools`,
by exact name, so they never ask. This was proven on a real signed-in `init` and on the request
the model actually received. One table, `pi-runtime/policy/claude-artifacts.ts`, feeds the
driver's allow and disallow lists, the policy routing and the card rows. A new test,
`claude-driver/artifacts.test.mjs`, holds that table to a signed-in recording of the bundled CLI.
It fails on any other SDK until someone re-records the fixture, and it fails if one row is removed
(shown). One finding the brief did not expect: **signed out, CLI 2.1.346 still offers the old
`ArtifactComments` and `ArtifactData` built-ins.** Removing them from `DISALLOWED_TOOLS`, as the
brief suggested, would have refused every signed-out Claude chat at start. They stay off.

## 1. Version choice and what changed between 0.3.321 and 0.3.346

`npm view` on 2026-12-12 listed 0.3.341 (2026-12-09), 0.3.345 (12-10) and **0.3.346** (12-11, the
newest).
- **Choice: 0.3.346**, because the brief asked for the newest compatible version. It was published
  the day before this step.
- Its `claudeCodeVersion`/manifest is **2.1.346**. The 41 model-visible `claude-artifacts` tools
  match step 1's 0.3.341 count, and `BUILTIN_TOOL_NAMES` is identical between 0.3.341 and 0.3.346.
- **Lock:** regenerated with `npm install --package-lock-only --ignore-scripts
  --legacy-peer-deps=false`, as step 1 requires. The diff only changes the 9 SDK version lines
  (the SDK and its 8 platform packages). The peer ranges are unchanged (`zod ^4`,
  `@anthropic-ai/sdk >=0.93`, `@modelcontextprotocol/sdk ^1.29`).

**`sdk.d.ts` 0.3.321 → 0.3.346**, from the npm tarballs:
- **No export was removed.**
- **New exports:** `archiveSession`, `unarchiveSession`, `matchDeniedModels`, `DeniedModelsMatch`,
  `InterruptHookInput`, `PreSkillShellCommandHookInput`/`…SpecificOutput`,
  `SDKControlSetPermissionModeResponse`.
- **`Options`:** gained `askWhenAutoModeCannotCheck`, `mcpServersDelivery` and `settingsDelivery`.
  Nothing was removed.
- **`Query`:** `setPermissionMode` now returns a response object. The driver does not call it.
- **What the driver uses still exists:** `query`, `tool`, `createSdkMcpServer`,
  `getSessionMessages`, `interrupt`, `close`, `applyFlagSettings`, `setMaxThinkingTokens`,
  `supportedCommands`, `supportedModels`.
- **Artifacts wording:** "Turn the Artifact tool on or off" became "Turn Artifacts on or off".
  `matchedAskRule` documents that ask rules reach "the Artifacts server's tools" under the name
  `Artifact`.
- **No CLI changelog ships** in either the SDK package or the darwin-arm64 package.

## 2. The claude-artifacts tools and the decision

**Sources:**
- **Tool names and annotations:** `mcpServerStatus()` after the `init` of a signed-in `query()`
  run with the driver's options. The account was signed in to claude.ai (Ultra); the run stopped
  before any reply.
- **Descriptions and input keys:** the Messages request itself. The CLI was pointed at a
  `127.0.0.1` stub that kept only the request's `tools` and answered 400. Headers were never read
  or stored.
- **Recording:** both sources are recorded in
  `pi-runtime/claude-driver/fixtures/claude-artifacts-tools.json` by the committed recorder
  `fixtures/record-artifacts.mjs`. A second run of the recorder reproduced the fixture byte for
  byte.
- **Counts:** the server lists **42** tools. `authorize_upload` is in the status list but not in
  `init` and has no description: Claude Code keeps it out of the model's list. So the model sees
  **41**.

**What the old tool could do.** The old `Artifact` tool of CLI 2.1.321 was one tool with
`action` ∈ publish, read, list, delete, open, pin, unpin, quickstart:
- publish took `file_path`/`files` (including `{artifact, path}` copies), `asset: true` uploads,
  `from_url` + `asset_ids` copies, `type_url` and `capabilities`;
- read took `path`/`paths`, assets and `type_url`;
- list took the scopes mine/shared/all/types/files/assets;
- delete deleted an artifact or an asset.

Sources: the old binary's action table (`publish`, `list`, `read`, `list_types`, `describe_type`,
`quickstart`, … `delete`, `pin`, `unpin`) and this session's own copy of the 0.3.321 tool schema.
`ArtifactComments` and `ArtifactData` were separate tools that the driver refused (D4).

**Rule applied:** a new tool is allowed when an old `Artifact` call could have the same effect.
Tools that stand for the refused `ArtifactComments`/`ArtifactData` stay off.

**How allowed tools are decided** (claude-host.ts `decide`):
- **publish**, **delete** and **read-other** (`read_shared_artifact`, which Claude Code itself
  says asks before each read) ask the owner on **every call, at every level**. This is D4, as the
  old `Artifact` was asked, through `requestToolUse(..., {held: owner-rule, asksEveryCall})`.
- **read** and **pin** are decided as any MCP tool: the tool gate, i.e. `tools.mcp`/overrides,
  the floor and the judge.
- **Off tools:** refused if they ever arrive. So is any `mcp__claude-artifacts__*` name missing
  from the table.

| Tool | Description (first sentence, verbatim) | Decision | Old `Artifact` equivalent | Why off |
|---|---|---|---|---|
| `authorize_upload` | (not offered to the model; no description) | off | none (Claude Code's own; not in init) | not a model tool: Claude Code keeps it out of the model's list |
| `copy_asset` | Copy assets from one artifact (from) into another of yours (slug). | **allowed: asks every call** | publish with asset: true, from_url and asset_ids |  |
| `copy_file` | Copy published files, such as fonts or images, from another artifact into this one, on the server, and publish them there as one new version that keeps every other file. | **allowed: asks every call** | publish with files copied from another artifact |  |
| `create_from_type` | Create a new artifact of yours, private and holding a copy of the type's release, from a type that list_types shows or from another artifact of your organization that is set up as a type. | **allowed: asks every call** | publish with type_url |  |
| `db_get` | Read one document by path. | off | ArtifactData (refused) | an artifact's database: ArtifactData was never offered |
| `db_list` | List the documents in a collection the user may read, a page at a time. | off | ArtifactData (refused) | an artifact's database: ArtifactData was never offered |
| `db_profiles` | The names behind ids found in this artifact's data, comments or events, for the people the user can see on this artifact. | off | ArtifactData (refused) | an artifact's database: ArtifactData was never offered |
| `db_query` | Find the documents in a collection that match filters, optionally sorted. | off | ArtifactData (refused) | an artifact's database: ArtifactData was never offered |
| `db_rules_get` | The access rules the artifact's database enforces, as the artifact declares them. | off | ArtifactData (refused) | an artifact's database: ArtifactData was never offered |
| `db_str_replace` | Replace text inside one string field of a document, without sending the whole field. | off | ArtifactData (refused) | an artifact's database: ArtifactData was never offered |
| `db_usage` | How many documents the database holds, and its limit. | off | ArtifactData (refused) | an artifact's database: ArtifactData was never offered |
| `db_whoami` | The user's id in this artifact's data (the id per-user documents are keyed on) and the role this call ran at. | off | ArtifactData (refused) | an artifact's database: ArtifactData was never offered |
| `db_write` | Write documents. | off | ArtifactData (refused) | an artifact's database: ArtifactData was never offered |
| `declare_capabilities` | Set what an artifact's page may use, such as a connector or an upload: | off (owner, 12 Dec, step 2) | publish with capabilities | lets a page use connectors, uploads and its own database: wider than the old Artifact tool |
| `delete_artifact` | Permanently delete an artifact the user owns. | **allowed: asks every call** | delete |  |
| `delete_asset` | Delete one asset from an artifact of yours that nobody else can open, or whose 'read' value is 'users', 'org' or 'public' and is given in shared_live, with the artifact's title in artifact_title. | **allowed: asks every call** | delete with path (an asset id) |  |
| `describe_capabilities` | What an artifact's page can do beyond static HTML for the user: | **allowed: as an MCP tool** | quickstart (the capabilities a page may declare) |  |
| `describe_type` | Describe one artifact type from list_types: | **allowed: as an MCP tool** | read with type_url |  |
| `edit_version` | Publish a new version of an artifact you own, or of one in your organization that you can edit (some clients refuse any artifact but your own as owner-only), by replacing text in its current document: | **allowed: asks every call** | publish (republish an edited page) |  |
| `get_artifact` | Read an artifact's current state without its content: | **allowed: as an MCP tool** | read (its state) |  |
| `guide` | Call this first, with intent, before making a new deck, document for others (not one that belongs in the codebase), visual design, design system (even one built from the codebase), spreadsheet, dashboard, whiteboard or other page for which no file format was named: | **allowed: as an MCP tool** | quickstart |  |
| `list_artifacts` | List artifacts in your organization that you can open: | **allowed: as an MCP tool** | list (mine, shared, all) |  |
| `list_assets` | List an artifact's assets (opaque_id, url, content_type, size_bytes and sha256 of each) and how much of its asset allowance is used. | **allowed: as an MCP tool** | list with scope assets |  |
| `list_files` | List the files in the version you are served of an artifact: | **allowed: as an MCP tool** | list with scope files |  |
| `list_types` | List the artifact types this account can see, in catalog order: | **allowed: as an MCP tool** | list with scope types |  |
| `pin_artifact` | Pin an artifact to the user's sidebar on claude.ai so they can find it again. | **allowed: as an MCP tool** | pin |  |
| `publish_files` | Publish an artifact from files on disk: | **allowed: asks every call** | publish (file_path, files) |  |
| `publish_version` | Publish an artifact: | **allowed: asks every call** | publish (a page) |  |
| `read_all_comments` | Read the comment threads that read_comments held back. | off | ArtifactComments (refused) | comments: ArtifactComments was never offered |
| `read_artifact` | Read the current document of an artifact: | **allowed: as an MCP tool** | read |  |
| `read_asset` | Read one asset of an artifact the user owns. | **allowed: as an MCP tool** | read with path (an asset id) |  |
| `read_comments` | Read the comment threads on an artifact the user can open. | off | ArtifactComments (refused) | comments: ArtifactComments was never offered |
| `read_declaration` | Read what an artifact declares: | **allowed: as an MCP tool** | read (what publish's capabilities declared) |  |
| `read_file` | Read a file, or several, in the version you are served of an artifact, by path from list_files. | **allowed: as an MCP tool** | read with path or paths |  |
| `read_shared_artifact` | Read the current document of an artifact that read_artifact refused. | **allowed: asks every call** | read (another person's artifact) |  |
| `reply_comment` | Reply in a comment thread that was sent to Claude, or, with asked_in and only as that argument's description says, in one that nobody sent. | off | ArtifactComments (refused) | comments: ArtifactComments was never offered |
| `reply_shared_comment` | Reply in a comment thread that was sent to Claude, or, with asked_in and only as that argument's description says, in one that nobody sent. | off | ArtifactComments (refused) | comments: ArtifactComments was never offered |
| `resolve_comment` | Mark a comment thread as resolved. | off | ArtifactComments (refused) | comments: ArtifactComments was never offered |
| `unpin_artifact` | Remove an artifact from the user's pinned list on claude.ai. | **allowed: as an MCP tool** | unpin |  |
| `unwatch` | Stop waking this chat for comments on an artifact. | off | ArtifactComments (refused) | the other half of watch |
| `upload_asset` | Add local files to an artifact as assets, which its page loads by url. | **allowed: asks every call** | publish with asset: true |  |
| `watch` | Wake this chat when the user sends a comment to Claude on an artifact the user can edit. | off | ArtifactComments (refused) | wakes a chat on comments, which are off; only a cloud session can be woken |

Counts (after step 2): 7 publish, 2 delete, 1 read-other, 12 read, 2 pin (**24 allowed**); 9 database,
5 comments, watch, unwatch, `declare_capabilities`, authorize_upload (**18 off**). Before step 2:
25 allowed, 17 off (`declare_capabilities` was a publish tool). Full descriptions and input keys:
the fixture.

Calls I would flag to the owner (see open questions): `publish_version` and `edit_version` are
allowed as republishes (the old tool republished only from a file); `declare_capabilities` was
allowed because old `publish` took `capabilities` (owner turned it off in step 2); the 14 read/pin tools no longer ask by default
(the old single tool asked on every action, reads included).

## 3. How the off tools are kept from the model

- `disallowedTools` with the exact `mcp__claude-artifacts__<name>` names works. A signed-in `init`
  with the committed driver lists (`target/sdk-artifacts/signed-final.json`, not committed): **29
  tools = Glob, Read, WebFetch, WebSearch + exactly the 25 allowed**, `mcp_servers`
  `claude-artifacts` (dynamic, connected); the Messages request the model received carried the **same 29** (plus Claude Code's own
  `DeferredToolPlaceholder`). Before (driver options of the base): 45 = 4 + 41.
- Dropping `Artifact` from `tools` removes the whole server (init: 4 tools). So `Artifact` stays in
  `BUILTIN_TOOLS` as the server's switch (`ARTIFACTS_SWITCH`), with `CLAUDE_CODE_ARTIFACT=1`.
- **Signed out** (a `query()` in the sandbox, no keychain): init lists `Artifact, ArtifactComments,
  ArtifactData, Glob, Read, WebFetch, WebSearch`, no server. With `ArtifactComments`/`ArtifactData`
  in `disallowedTools` (kept, now `ARTIFACT_BUILTINS_OFF` in the table): `Artifact, Glob, Read,
  WebFetch, WebSearch`, which the driver allows. The old `Artifact` built-in keeps its old policy
  path (asks every call) and card rows.

## 4. Changes

| File | Change |
|---|---|
| `pi-runtime/package.json`, `package-lock.json` | SDK 0.3.321 → 0.3.346 |
| `pi-runtime/policy/claude-artifacts.ts` (new) | **the table**: 42 rows (name, old equivalent, use or off reason, card titles en/zh); derived `ARTIFACT_ALLOWED`, `ARTIFACT_DISALLOWED`, `ARTIFACT_BUILTINS_OFF`, `artifactTool`, `asksEveryCall`, `ASK_REASONS` |
| `pi-runtime/claude-driver/driver.ts` | `DISALLOWED_TOOLS` = old built-ins off + the table's off tools; `builtinOffers()` adds the allowed tools to the init allowlist when `Artifact` is asked for (a profile list without `Artifact` gets none) |
| `pi-runtime/claude-driver/claude-host.ts` | `decide`: publish/delete/read-other ask every call (D4), read/pin as MCP tools, off or unknown `claude-artifacts` names refused |
| `pi-runtime/policy/card.ts` | `TOOL_CARDS` gets one row per allowed tool from the table (category, effect, reversibility by use; host claude.ai); placeholders take `{a\|b}` (first key with a value) and dotted keys (`files.0.path`) |
| `protocol/vectors/tool-kinds-v1.json` | two claude rows: `mcp__claude-artifacts__publish_files` / `delete_artifact` decode as `Mcp` (server `claude-artifacts`), as Rust's `claude_typed_call` and the driver already do |
| `pi-runtime/claude-driver/artifacts.test.mjs` (new, in `npm test` and the packaging script) | 10 tests, below |
| `pi-runtime/claude-driver/fixtures/` (new) | `claude-artifacts-tools.json` (signed-in recording, CLI 2.1.346, + the signed-out init), `record-artifacts.mjs` (the recorder) |
| `driver.test.mjs`, `driver.staged.test.mjs`, `scripts/ci/test_release.py`, `claude-driver/README.md` | disallowed names; the staged SDK version from `package.json` instead of a literal; README |

`protocol/vectors/tool-display-v1.json` is not on this base (it lives on the unmerged
`cypher/tool-catalogue`), so the chips are the generic MCP chip, "MCP claude-artifacts ·
publish_files" (seen live).

## 5. The guard against the next SDK change (no sign-in needed)

What can and cannot be read without a sign-in:
- **Not the tool set.** The CLI is a 320 MB compiled binary. Not every tool name is in its plain
  strings (`read_all_comments` is missing), and no description is. The typings list only built-ins.
- **So the guard is the recording plus a version pin.** `artifacts.test.mjs`:
  1. the table's names equal the recorded server's 42, each row allowed or off, titles in both
     languages;
  2. **the recorded SDK/CLI (0.3.346 / 2.1.346) equals the installed one**, else it fails and says
     to run the recorder signed in and classify new tools;
  3. the SDK's `BUILTIN_TOOL_NAMES` still has every built-in the driver asks for, `Artifact` among
     them;
  4. every off tool and the old built-ins are in `disallowedTools`, no allowed tool is; the allowed
     set is exactly the owner's 25 (24 since step 2, which also asserts the 24/18 counts and that
     `declare_capabilities` is disallowed);
  5. every allowed tool has a card row on claude.ai with filled titles;
  6. the **recorded signed-in init**, minus `disallowedTools`, starts a driver;
  7. the **recorded signed-out init** starts one, and without the two old names it does not;
  8. an init still offering an off tool, or a `claude-artifacts` tool the table lacks, fails the
     start;
  9. a profile `tools` list without `Artifact` gets none of them;
  10. policy at Full access with permission control off: each publish/delete/read-other tool asks
      (card title = its row), reads and pins allowed, off and unknown names denied.
- **Shown failing**, logs in `target/sdk-artifacts/`, restored with `git checkout`:
  - removing the `guide` row → 3 failures (unclassified `guide`, the owner's list, the signed-in
    init);
  - removing the `db_write` row → 2 failures (unclassified, the signed-in init refuses
    `db_write`).

## 6. Gates (exact counts; `PI_*`/`CYPHER_*` of this session scrubbed)

| Gate | Result |
|---|---|
| `npm test` (Node 24.19 with `gh` on PATH) | **679 tests: 678 pass, 0 fail, 1 skip** (the provider lifecycle test needing `PI_PACKAGE_DIR`, as in steps 1 and 2). Base was 669; +10 is `artifacts.test.mjs`. A first run without `/opt/homebrew/bin` on PATH failed 1 permissions test on "`gh` was not found" (environment); rerun of that file 114/114 |
| `npm run test:staged` against the hand-built stage (Node 24.24.0), **in the sandbox** | **43 files/tests: 42 pass, 1 fail**: `cypher-permissions.staged` cannot `mkdtemp` under `$HOME` in the sandbox (EPERM). Not rerun outside: step 2 reports that run now always asks the owner. My change does not touch the Pi permission extension; card text is covered by `npm test`'s card suites |
| `driver.staged` + `artifacts.test` on the stage's Node | 14/14 |
| `scripts/ci/pi-runtime-smoke.mjs` on the stage | passed |
| `python3 -m unittest test_release test_changed_areas` | 90/90 (73 + 17) |
| `cypher-engine` lib | **547 pass, 0 fail, 2 ignored** |
| `cypher-harness` (lib, claude, mock, pi, shell_env_resolution) | **118 + 20 + 6 + 74 + 1 = 219** |
| `cypher-doc` lib + `old_client_decode` (reads tool-kinds-v1) | 155 + 4 |
| `cypher-ui` `tool_kinds_chip_vectors` (new vector rows) | 1/1 |
| `cargo clippy -p cypher-harness -p cypher-engine --all-targets -- -D warnings` | clean |
| `cargo fmt --all --check` | clean |
| `cypher-engine` `it` | **not run** (no Rust source changed; step 2 ran it on the same Rust) |
| iOS `ToolKindsChipTests` (reads the new vector rows) | **not run** (no xcodebuild). The rows are `kind: mcp`, `piTwin: null`, the case both tests already accept for the existing owner-MCP row |

## 7. Live (instance `sdk-artifacts`, launchd `dev.cypher.sdk-artifacts`, now stopped and booted out)

**Setup.**
- Desktop built from this branch (`development,dev-capture`).
- `CYPHER_HARNESS=pi`, and `CYPHER_PI_RUNTIME_DIR` = a hand-built stage,
  `target/sdk-artifacts/stage/cypher-pi-runtime-1.10.0.1-macos-arm64`. It was made by
  `target/sdk-artifacts/build-stage.sh` (the packaging script's staging lines, Node 24.24.0, SHA-256
  checked) without the pruning, tests and archive. The packaging script was not run.
- The project folder is `target/sdk-artifacts/live-project`. Chats were made with
  `rpc_probe Mutate`, Claude Haiku 5.5, and driven with `dev-instance.sh drive`.
- Claude was signed in through the owner's normal Claude Code sign-in. Permission control was left
  at the fresh instance's default.

| Check | Status |
|---|---|
| Signed-in Claude chat starts and answers on SDK 0.3.346 | **seen**: "pong-sdk-346" (`claude-sdk-artifacts/1-claude-chat-answers.jpg`) |
| It makes an artifact | **seen**: Cypher's `write` made `sdk-check.html`; `publish_files` raised Cypher's card: "Data leaves this machine · Publish `SDK artifact check` on claude.ai", target `claude.ai via mcp__claude-artifacts__publish_files`, effect and reversibility from the table (`2-publish-card.jpg`). Allowed once, the artifact was published private (read: owner) (`3-artifact-published.jpg`). Its HTML, read back, is the heading and sentence asked for |
| A read-class tool runs without a card | **seen** in a second chat, on the stage with the final driver: `read_artifact` returned the heading, no card (`4-read-artifact-no-card.jpg`) |
| Off tools absent from a real signed-in session | **shown by probe**, not in the UI: 29-tool init and model request (§3) |
| Signed-out chat starts | **not seen live** (the instance shares the owner's sign-in). Shown by a signed-out `query()` init in the sandbox (§3) plus test 7 replaying it through the driver |
| The first chat's session ran on the stage before the signed-out fix (`474eecff`) | yes. That fix only adds two `disallowedTools` names, which the signed-in init never lists. The second chat ran with it |

**Unexplained latency.**
- In the live chat, the allowed `publish_files` returned after **30 s**, and the final answer came
  1 min 40 s later ("Worked for 3m 18s").
- The same call from a plain `query()` with the driver's options took **2 s**.
- I did not find the cause. The machine was shared with three other sessions; Cypher's policy path
  had already answered (the result arrived after the allow).
- Not a hang. Not investigated further.

## 8. Where the brief was wrong

- **"`DISALLOWED_TOOLS` still names `ArtifactComments`/`ArtifactData`"**, i.e. that they name
  nothing now. That is false. CLI 2.1.346 offers both again whenever the Artifacts server is not
  there, and signed out it is not there. Dropping them, which I did in the first commit and caught
  in the signed-out check, would refuse **every signed-out Claude chat** at start. They stay, now
  as table data.
- **"41 tools".** The server lists 42. `authorize_upload` is not offered to the model; it is kept
  off anyway.
- **"Read the tool names out of the installed CLI bundle/SDK typings".** This cannot be done
  reliably. The CLI is a compiled binary, one name is not in its strings, and descriptions are not
  there at all. The typings list built-ins only. So the guard is a recording plus a version pin
  (§5), and it needs a signed-in re-recording at every SDK bump.
- **"A server-level setting".** None was needed, and none was found that keeps some tools of the
  server. Dropping `Artifact` turns off the whole server.
- **"The tool-display catalogue (`protocol/vectors/tool-display-v1.json` if present)".** It is not
  on this base. Only `tool-kinds-v1.json` rows were added.
- **Old behaviour, for the record.** The old `Artifact` asked the owner on **every** action,
  including read, list and quickstart: Cypher's hook routed the whole tool to the owner. The new
  split (reads and pins as MCP tools) is less strict than before. See the open questions.

## 9. Open questions for the owner

Owner's answers (12 Dec, carried out in step 2): 1 keep as is (reads and pins on the MCP setting);
2 keep both republish tools; 3 **turn `declare_capabilities` off** (done: 24 allowed, 18 off);
4 keep the Always/This-chat buttons; 6 the signed-in re-record is accepted.

1. **Reads and pins without a card.** Should the 12 read tools and pin/unpin ask on every call, as
   the old `Artifact` did? Today they follow the MCP tool setting (`tools.mcp`, default allow), so
   `read_artifact` ran with no card. The table makes it a one-word change per row (`use`).
2. **Two republish tools.** Keep `publish_version` (whole page as text) and `edit_version`
   (server-side text edit) allowed? Each asks on every call. The old tool republished only from a
   file (`publish_files` here).
3. **`declare_capabilities`.** Keep it allowed? It asks on every call. It lets a page use
   connectors, uploads, Claude calls and its own database (for the page's viewers; the `db_*` tools
   stay off for the model). The old `publish` took `capabilities`.
4. **Owner-every-call cards still offer "Always allow" / "Allow for this chat"**, as the old
   `Artifact` card did (test "held on every call … the buttons stay"). With `asksEveryCall`, no kept
   option is used. Is that wording acceptable?
5. **The question line shows the raw name** "Allow the agent to use
   mcp__claude-artifacts__publish_files?". The card title is the human one. The tool chip is the
   generic "MCP claude-artifacts · publish_files" until the tool catalogue lands; it then needs
   rows for these tools.
6. **Every SDK bump now fails `artifacts.test.mjs`** until someone signed in runs
   `record-artifacts.mjs` (CI has no sign-in). That is the intended guard. Confirm it is acceptable
   in the release routine.
7. **0.3.346 is one day old.** 0.3.341 would behave the same here (same built-ins, 41
   model-visible tools in step 1's probe). It was not re-probed in this step.
8. **Stale names in `DISALLOWED_TOOLS`.** `BashOutput`, `MultiEdit`, `LS` and `SlashCommand` are
   neither 2.1.346 built-ins nor legacy aliases. They are harmless and were left as they are.

## 10. Leftovers (nothing deleted)

- **On the owner's claude.ai account, two private test artifacts:**
  - "SDK artifact check", `https://claude.ai/artifact/Cog9xCDi7UxZ46FLQQyAfj` (live chat);
  - "SDK publish probe off", `https://claude.ai/artifact/367HbfhvBYeGew3ikfDFbT` (diagnostic
    probe).

  The owner may delete them; I did not, because a delete is the owner's call.
- **Instance data:** `~/.cypher-development/local-engine-sdk-artifacts` and `local-ui-sdk-artifacts`.
  Both processes are stopped and the launchd job is booted out.
- **Claude Code transcripts** of the two live chats, under `~/.claude/projects/…-target-sdk-artifacts-live-project/`.
- **`target/sdk-artifacts/`:** the stage (~600 MB), the plist, `launch.sh`, `rpc.sh`, the probes
  (`probe-init.mjs`, `probe-publish.mjs`, `build-stage.sh`), the probe outputs (JSON), logs and
  screenshots.
- **`target/debug`:** the desktop and `rpc_probe` builds.
- **Scratch:** the npm tarballs of 0.3.321/0.3.341/0.3.346 and the CLI binaries, and Node 24.24.0.
