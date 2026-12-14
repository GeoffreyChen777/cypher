# Tool kept input — what every tool call keeps in the chat doc

Branch `cypher/tool-kept-input` (from `cypher/agy-round-4` @ `daa8eec1`), 2026-12-11. Commit only; nothing pushed.

Owner's request: "开个任务。那我们重整一下所有的工具，保留必要的信息即可。" Before this change `crates/doc/src/parts.rs`
`sanitize_tool_call` dropped **all** input of `Unknown` and `Mcp` calls except a 5-row `KEPT_INPUT` table and a
subagent special case, so most expanded rows (every agy built-in, every Cypher MCP tool, every owner MCP tool) said
"Input details not retained in chat", and many chips had no detail at all after a reload.

## The rule: one table

The rule is now one data table: the `keep` column of every row of the tool catalogue,
`protocol/vectors/tool-display-v1.json` (101 rows), plus its `kept` section (forbidden names, the generic MCP
argument rule, and the empty-row line). There is no per-tool code.

- `cypher-proto` `crates/proto/src/view/tool_kept.rs`: `kept_input` (what an `Unknown`/`Mcp` call keeps),
  `kept_args` (generic MCP rule), `kept_lines` (the expanded row's labelled lines), `forbidden_key`, `cap_chars`.
  `catalogue_detail` reads the chip's detail field as kept (or under any input name it is kept from).
- `cypher-doc` `sanitize_tool_call`: typed calls as before; `Unknown` and `Mcp` keep `kept_input`. `KEPT_INPUT`
  and the subagent special case are gone, folded into the table (`codemode`, `tool_search`, `record_decision`,
  `list_decisions`, `finish_topic` and `subagent` rows). The same rule applies to encrypted and plaintext chats
  (sanitize runs before either path).
- A spec is `{field, label, from?, cap?, type?, items?, text?, keep?}`. `field` is the kept name, and `from` lists the
  input spellings it is read from (Claude `file_path`, agy `Path`/`AbsolutePath`, …). The kept name is always read
  first, so keeping is idempotent. `type` is text (the default; a string capped on a char boundary, or a number/bool
  as is), bool, number, list (`items` count cap; each item is a capped string, or an object reduced by `keep` or to
  its first `text` field), object (reduced by `keep`) or args (the generic rule).
- Typed rows (`kind`) document their typed fields (uncut, as the typed call always kept them); a cypher-doc test
  checks they agree with `sanitize_tool_call`.
- A tool with no row keeps nothing, as before. An MCP call (kind `mcp`, or an `mcp_…`/`mcp__…` name with no row)
  keeps the generic summary.

### Full table

| Row | Names | Kept fields (cap, chars) | Detail | Why |
|---|---|---|---|---|
| exec | kind `exec` | `command` (uncut) | command | typed: the command is the call (as before) |
| readFile | kind `readFile` | `path` (uncut) | path | typed (as before) |
| writeFile | kind `writeFile` | `path` (uncut) | path | typed; content dropped |
| editFile | kind `editFile` | `path` (uncut) | path | typed; old/new strings dropped |
| applyPatch | kind `applyPatch` | `path` (uncut) | path | typed (as before) |
| search | kind `search` | `pattern` (uncut); `path` (uncut) | pattern | typed (as before) |
| glob | kind `glob` | `pattern` (uncut) | pattern | typed (as before) |
| webFetch | kind `webFetch` | `url` (uncut) | url | typed; prompt dropped |
| webSearch | kind `webSearch` | `query` (uncut) | query | typed (as before) |
| todo | kind `todo` | `items` (uncut) | items | typed: the plan items (as before) |
| mcp | kind `mcp` | `server` (uncut); `tool` (uncut); `input` (args rule) | server | server + tool name the call; a short scalar summary says what it was asked |
| codemode | codemode | `code` (≤8000) | code | the script is the call (old cap kept) |
| tool_search | tool_search, ToolSearch | `query` (≤500) | query | the query (as before) |
| subagent | subagent, invoke_subagent, Task, Agent | `agent` ← subagent_type/TypeName (≤120); `description` (≤200); `task` ← prompt/Prompt (≤500); `async` ← run_in_background (bool) | agent | who was asked, what, and whether in background; cwd/timeout/model dropped (Claude Task and agy invoke_subagent spell them differently) |
| send_message | send_message | `to` ← Recipient (≤120); `wait` (bool) | to | who; the message text is `content` (forbidden name), see Open |
| reply_message | reply_message | `message_id` (≤120) | message_id | which message was answered; text is `content` |
| read_inbox | read_inbox | — (nothing) | — | no input |
| ask_user | ask_user, ask_question, AskUserQuestion | `question` (≤300); `options` (8× ≤80); `questions` (4× {`question` (≤300), `options` (8× ≤80)}) | question | the question and its options; context/timeout dropped |
| request_permission | request_permission, ask_permission, ask_custom_permission | `capability` (≤40); `paths` (6× ≤200); `reason` (≤500) | reason | what access, for which paths, why |
| list_permissions | list_permissions | — (nothing) | — | no input |
| goal_complete | goal_complete | `summary` (≤500) | summary | the summary is the point |
| goal_blocked | goal_blocked | `reason` (≤500); `evidence` (≤300) | reason | reason + evidence; goal_id is noise |
| goal_wait | goal_wait | `reason` (≤500); `resume_after_ms` (number) | reason | why + wake deadline |
| web_search | web_search, search_web, WebSearch | `query` (≤300); `domain` (≤120) | query | query + site |
| web_fetch | web_fetch, read_url_content, WebFetch | `url` ← Url (≤500) | url | the URL (agy read_url_content: Url) |
| apply_patch | apply_patch | — (nothing) | — | the patch is bulk; nothing safe and short |
| bash | Bash | `command` (≤4000); `description` (≤200); `run_in_background` (bool) | command | Claude Bash is unknown (not typed): command (capped) + its one-line description |
| read | Read, view_file, view_file_outline, view_code_item, NotebookRead | `path` ← file_path/notebook_path/Path/AbsolutePath/File/DirectoryPath (≤300) | path | path under each runtime's spelling |
| write | Write, write_file | `path` ← file_path/notebook_path/Path/AbsolutePath/File/DirectoryPath (≤300) | path | path; Content never |
| edit | Edit, MultiEdit, NotebookEdit, edit_file | `path` ← file_path/notebook_path/Path/AbsolutePath/File/DirectoryPath (≤300) | path | path; Edits/old/new never |
| grep | Grep, grep_search, code_search | `pattern` ← Query/Pattern (≤300); `path` ← SearchPath/SearchDirectory/Path (≤300); `glob` (≤120) | pattern | pattern, where, which files |
| find_files | Glob, find_by_name | `pattern` ← Pattern (≤300); `path` ← SearchDirectory/Path (≤300) | pattern | pattern, where |
| list_dir | LS, list_dir | `path` ← file_path/notebook_path/Path/AbsolutePath/File/DirectoryPath (≤300) | path | path |
| todo_write | TodoWrite, update_steps | `items` ← todos/steps (12× ≤200) | — | step titles (leftover rows; TodoWrite/update_steps are typed) |
| read_output | BashOutput, read_terminal, command_status | `id` ← bash_id/shell_id/CommandId (≤120) | — | which background command |
| kill_shell | KillShell, KillBash | `id` ← shell_id/bash_id (≤120) | — | which command |
| send_command_input | send_command_input | `id` ← CommandId (≤120) | — | which command; the Input (stdin, may be a password) never |
| exit_plan_mode | ExitPlanMode | `plan` (≤1000) | — | the plan text |
| skill | Skill | `skill` (≤120) | skill | which skill |
| slash_command | SlashCommand | `command` (≤300) | command | the command line |
| artifact | Artifact | `action` (≤40); `path` ← file_path (≤300); `url` (≤300); `description` (≤200) | action | action, file, artifact URL, description |
| artifact_comments | ArtifactComments | `url` (≤300) | — | which artifact |
| artifact_data | ArtifactData | `url` (≤300) | — | which artifact |
| manage_task | manage_task | `action` ← Action (≤40); `task` ← TaskId/task_id (≤120) | — | action + task id; Input never |
| define_subagent | define_subagent | `name` ← Name (≤120); `description` ← Description (≤300) | — | name + description; SystemPrompt (bulk) never |
| manage_subagents | manage_subagents | `action` ← Action (≤40); `ids` ← ConversationIds (8× ≤120) | — | action + which |
| manage_inbox | manage_inbox | `action` ← Action (≤40) | — | action |
| swarm | swarm | `action` (≤40); `title` (≤200); `name` (≤120); `n` (number) | — | action, title, name, size |
| schedule | schedule | `cron` ← CronExpression (≤120); `seconds` ← DurationSeconds (number); `prompt` ← Prompt (≤500) | — | cron/period + prompt |
| run_workflow | run_workflow | `description` ← Description (≤300); `script_path` ← ScriptPath (≤300); `cwd` ← Cwd (≤300) | — | description, script path, folder; Script body never |
| update_focus | update_focus | `focus` (≤300) | — | the focus |
| generate_image | generate_image | `prompt` ← Prompt (≤500); `image_name` ← ImageName (≤200); `aspect` ← AspectRatio (≤20); `references` ← ImagePaths (4× ≤300) | — | prompt, image name (where it was written), ratio, reference paths |
| finish | finish | — (nothing) | — | no input |
| list_resources | list_resources, ListMcpResourcesTool | `ServerName` ← server (≤120) | ServerName | server |
| read_resource | read_resource, ReadMcpResourceTool | `ServerName` ← server (≤120); `uri` ← Uri (≤300) | ServerName | server + resource URI |
| call_mcp_tool | call_mcp_tool | `ServerName` (≤120); `ToolName` (≤120); `Arguments` (args rule) | ServerName | server + tool + scalar summary of Arguments (also a JSON string) |
| search_marketplace | search_marketplace | `query` ← Query (≤200) | — | query |
| list_plugin_accounts | list_plugin_accounts | — (nothing) | — | no input |
| browser | browser | `action` ← Action (≤40); `url` ← Url (≤500) | — | action + URL |
| browser_subagent | browser_subagent | `task` ← Task/Prompt/prompt (≤500) | — | the task |
| list_projects | list_projects | — (nothing) | — | no input |
| list_sessions | list_sessions | `project` (≤120); `status` (≤40); `since_hours` (number) | project | the filters |
| session_activity | session_activity | `since_hours` (number); `project` (≤120) | since_hours | window + project |
| search_sessions | search_sessions | `query` (≤300); `project` (≤120) | query | query + project |
| read_session | read_session | `session_id` (≤120); `from` (number) | session_id | which session, from where |
| project_git | project_git | `project` (≤120) | project | which project |
| propose_plan | propose_plan | `title` (≤200); `summary` (≤500); `steps` (12× ≤120) | title | title, summary, step titles; step details/level quote dropped |
| list_work | list_work | — (nothing) | — | no input |
| get_work | get_work | `work_id` (≤120) | work_id | which task |
| stop_work | stop_work | `work_id` (≤120) | — | which task |
| create_worktree | create_worktree | `project` (≤120); `branch` (≤200); `name` (≤200) | branch | project, base, new branch |
| start_session | start_session | `title` (≤200); `project` (≤120); `step` (≤120); `prompt` (≤500); `cwd` (≤300); `worktree` (bool) | title | title, project, step, task, folder, worktree |
| wait_for_session | wait_for_session | `session_id` (≤120); `timeout_s` (number) | session_id | which session, timeout |
| answer_session | answer_session | `session_id` (≤120); `answers` (8× ≤200); `text` (≤500) | session_id | which session + the answer |
| steer_session | steer_session | `session_id` (≤120); `message` (≤500) | session_id | which session + the message |
| stop_session | stop_session | `session_id` (≤120) | session_id | which session |
| update_step | update_step | `step` (≤120); `state` (≤40); `note` (≤200) | step | step, state, note |
| finish_work | finish_work | `outcome` (≤40); `result` (≤500) | outcome | outcome + result |
| list_routines | list_routines, list_schedule | — (nothing) | — | no input |
| save_routine | save_routine | `name` (≤200); `id` (≤120); `schedule` ({`kind` (≤40), `time` (≤20), `days` (7× ≤20), `minutes` (number), `at` (≤40)}); `prompt` (≤500); `project` (≤120); `enabled` (bool) | name | name, id, schedule, prompt, project, enabled; model/flags dropped |
| run_routine | run_routine | `id` (≤120); `note` (≤300) | — | which routine + note |
| delete_routine | delete_routine | `id` (≤120) | — | which routine |
| save_project_task | save_project_task | `name` (≤200); `id` (≤120); `schedule` ({`kind` (≤40), `time` (≤20), `days` (7× ≤20), `minutes` (number), `at` (≤40)}); `prompt` (≤500); `project` (≤120); `enabled` (bool) | name | as save_routine |
| list_activity | list_activity | `since_hours` (number); `kind` (≤40) | — | window + kind |
| list_shortcuts | list_shortcuts | — (nothing) | — | no input |
| save_shortcut | save_shortcut | `label` (≤60); `request` (≤500) | label | label + request |
| delete_shortcut | delete_shortcut | `id` (≤120) | — | which shortcut |
| list_connections | list_connections | — (nothing) | — | no input |
| ask_bot | ask_bot | `bot` (≤120); `question` (≤500) | bot | which workspace + the question |
| record_decision | record_decision | `decision` (≤300); `quote` (≤200) | decision | the decision + the owner words it rests on |
| list_decisions | list_decisions | `query` (≤500); `includeInactive` (bool) | query | query + include replaced |
| finish_topic | finish_topic | `title` (≤120); `summary` (≤500) | title | title + summary |
| memory_view | memory [view] | `command` (≤20); `path` (≤300); `view_range` (2× ≤20) | path | command, path, line range |
| memory_search | memory [search] | `command` (≤20); `query` (≤300) | query | command + query |
| memory_create | memory [create] | `command` (≤20); `path` (≤300) | path | command + path; file_text never |
| memory_update | memory [str_replace/insert] | `command` (≤20); `path` (≤300); `insert_line` (number) | path | command, path, insert line; old/new/insert text never |
| memory_delete | memory [delete] | `command` (≤20); `path` (≤300) | path | command + path |
| memory_rename | memory [rename] | `command` (≤20); `old_path` (≤300); `new_path` (≤300) | old_path | command, from, to |
| memory | memory | `command` (≤20); `path` (≤300); `query` (≤300) | path | command, path, query |
| search_history | search_history | `query` (≤300) | query | query |
| read_history | read_history | `session_id` (≤120); `from` (number) | — | which session, from where |


### Forbidden fields (never kept, in a row or by the generic rule)

A key is normalised (lower-case, letters and digits only: `old_string` → `oldstring`) and is forbidden when it
- equals one of: `content`, `contents`, `filetext`, `oldstring`, `newstring`, `oldstr`, `newstr`, `oldtext`, `newtext`, `inserttext`, `edits`, `replacement`, `target`, `env`, `environment`, `data`, `bytes`, `base64`, `blob`, `binary`, `image`, `imagedata`, `body`, `headers`, `cookie`, `cookies`, `authorization`, `auth`, `stdin`, `systemprompt`, `script`;
- contains one of: `token`, `secret`, `passw`, `passphrase`, `credential`, `apikey`, `privatekey`, `accesskey`, `cookie`;
- ends with: `key`, `keys`.

`keep_fields` checks this at runtime too: a spec whose kept name or any `from` name is forbidden keeps nothing,
whatever the table says. Tests: `no_row_keeps_a_forbidden_field` (every spec, nested ones included, plus a list of
names that must be forbidden, e.g. `GITHUB_TOKEN`, `apiKey`, `private_key`, `client_secret`, `Authorization`).

### The generic MCP argument rule (`kept.args`)

For a `mcp` call, or an `mcp_…` name with no row (agy's form for a server the chat did not pass), and for
`call_mcp_tool`'s `Arguments` (an object or a JSON string of one):
- only top-level **scalar** arguments (string, number, bool); arrays, objects and null are dropped;
- forbidden names are dropped;
- token-looking or bulk strings are dropped: with no whitespace, either longer than 200 chars, or starting
  with `eyJ` (a JWT), or at least 24 chars of `[A-Za-z0-9_-+=/]` with both letters and digits (API keys,
  hashes, bearer tokens);
- each string is capped at 120 chars; keys are taken in sorted order, at most 8, until keys + values
  reach 400 chars.

Why I judge it safe: it never keeps nested or bulk data, the name filter catches the usual credential names, and the
shape filter catches credentials under innocent names (`ref`, `id`). What it can still keep is a short, readable
scalar under an innocent name, for example a 20-char password in `value`; with a 120-char cap and an 8-key limit,
that is the residual risk. Encrypted chats encrypt it like the rest of the doc. If the owner wants zero residual risk,
set `maxKeys` to 0 and MCP calls keep server/tool only (no code change).

## Rendering

- Desktop (`crates/ui/src/transcript/rows/tools.rs` `call_block`): an MCP or extension call expands to
  `Label: value` lines in its row's order. A value of several lines (a list, a long task) goes under its `Label:` line,
  indented. A script still shows as its code. Typed calls are unchanged.
- iOS (`apps/ios/Cypher/Transcript/ToolKeptInput.swift`, `TranscriptRowViews.swift`): `SessionStore` decodes the kept
  input into `RenderToolCall.input`. An MCP or extension chip is now expandable (before this change only scripts were)
  and opens onto the same lines: the label in muted small text above the value. Labels come from the same catalogue,
  regenerated with `scripts/gen-tool-catalogue-swift.sh`. Chip details and the memory-row lookup read the kept input.
- When a call kept nothing, both clients show **"No details kept for this call"** (`kept.none`), instead of
  "Input details not retained in chat" with the raw tool name above it.

## Size impact (doc bytes per call, JSON of the kept `call`)

Measured on the 31 cases of `protocol/vectors/tool-kept-input-v1.json` (realistic, short inputs):
- mean **44 B before → 92 B after (+48 B per call)**, excluding the deliberate cap-test case;
- typical: ask_user 36 → 105, memory str_replace 47 → 109, Claude Task 32 → 123, save_routine 53 → 179,
  owner MCP create_issue 54 → 119, request_permission 46 → 185, agy edit_file 37 → 64; typed calls, codemode and
  rows that keep nothing are unchanged.
- busy chat of 200 tool calls: **≈ +10 KB** at the vector's mix. With long but realistic inputs (500-char tasks and
  prompts in a quarter of the calls) it is about +60 KB. For comparison, each call's kept output summary (up to 5
  lines) is usually already 100–400 B.
- Upper bound per call (all caps full; chars, ×1–3 for UTF-8): codemode 8000 (unchanged), ask_user ≈ 4.7k, bash 4.2k,
  todo_write 2.4k, answer_session 2.2k, propose_plan ≈ 2.1k, generate_image ≈ 1.9k; the median row ≈ 350; 10 rows keep
  nothing.

Old transcripts already lost their inputs and are not recovered. Their expanded rows now show the calm none line.

## Commits

- `c520062d` tool kept input: one table (catalogue keep column + kept rules) decides what every tool call keeps in the chat doc; sanitize reads it; desktop expands kept fields as labelled lines
- `c5c1b316` tool kept input on iOS: decode what a call kept, expand MCP/extension chips onto the catalogue's labelled lines (or the calm none line), chips read their detail from the kept input; ToolKeptInputTests read the shared vector
- `f356e9b7` tool kept input: tighter worst cases (ask_user question 300 / options 8x80, request_permission 6x200 paths, propose_plan 12x120 step titles)
- this report

## Tests and gates

New: `protocol/vectors/tool-kept-input-v1.json` (31 cases, call → kept → lines), driven by
cypher-doc `kept_input_vectors` (sanitize, idempotent), cypher-proto `kept_lines_vectors` (lines for both the kept
and the raw call, same row), and iOS `ToolKeptInputTests`. Also: `no_row_keeps_a_forbidden_field`,
`every_kept_string_is_capped` (every text/list has a cap, every list a count cap), `every_detail_field_is_kept`,
`kept_names_are_distinct`, `caps_cut_on_char_boundaries` (é/🙂 at the cut, list count + item caps),
`mcp_args_stay_within_their_budget`, `every_row_keeps_what_names_it` (a kept call resolves to its own row, memory by
its command), `typed_rows_document_the_typed_fields`, `named_caps_are_the_tables` (codemode 8000, subagent task 500,
decision 300, quote 200, topic title 120), desktop `kept_input_expands_to_labelled_lines`. Updated: doc decision/topic
and "unlisted tool clears its input" tests, desktop `call_block` tests, `tool-kinds-v1.json` chip of
`call_mcp_tool` (detail "" → "linear", because its ServerName is now kept), iOS `ToolKindsChipTests` catalogue-row
check (reads the call's input).

| Suite | Result | At |
|---|---|---|
| cypher-proto lib | 159 passed, 0 failed | f356e9b7 |
| cypher-doc lib | 152 passed, 0 failed | f356e9b7 |
| cypher-ui lib (transcript) | 182 passed, 0 failed | f356e9b7 |
| cypher-ui lib (full) | 1371 passed, 0 failed, 1 ignored | c520062d + iOS-only changes |
| cypher-harness lib | 121 passed, 0 failed | c520062d |
| cypher-engine lib | 544 passed, 0 failed, 2 ignored | c520062d |
| iOS CypherTests (own simulator 02458580-8831-48E7-900F-92F10BA1C433) | 909 executed, 4 skipped, 0 failures | c5c1b316 content |
| cargo fmt --check (proto, doc, ui) | clean | f356e9b7 |
| clippy --all-targets (proto, doc, ui) | clean (one `manual_contains` fixed) | f356e9b7 |
| swift-format lint --strict | my files clean; 4 findings in untouched files (ModelPickerSheet.swift, HarnessCatalog.swift), pre-existing (unchanged since daa8eec1) | — |

No failures, so nothing had to be checked against the base. Not re-run after `f356e9b7`: harness, engine, the full ui
lib and iOS. `f356e9b7` changed only cap numbers in the two vectors, the regenerated iOS data and one proto test.
iOS was not re-run because the disk was below the 3 GB line. Engine `it` and node suites were not run: no TS changed.

## Live check (desktop, own agy instance `tool-kept`, gemini-4-hydrogen)

Screenshots (absolute paths):
- /Users/administrator/.cypher/worktrees/cypher/cypher-tool-kept-input/target/tool-kept/shots/chat2.png: the question chip now reads "Question  Ship the average fix now?"
- /Users/administrator/.cypher/worktrees/cypher/cypher-tool-kept-input/target/tool-kept/shots/group.png: the chips now carry details: "Read memory MEMORY.md", "Searched history "average"", "Subagent reviewer"
- /Users/administrator/.cypher/worktrees/cypher/cypher-tool-kept-input/target/tool-kept/shots/expanded3.png: expanded rows "Command: view / Path: /project/MEMORY.md", "Query: average", "Agent: reviewer / Task: Say hello in one word. / In background: yes"
- /Users/administrator/.cypher/worktrees/cypher/cypher-tool-kept-input/target/tool-kept/shots/expanded5.png: agy `edit_file` expanded to "Path: …/notes.txt" (kept from agy's `Path`, no edit strings)

**Seen live:** Cypher MCP tools memory and search_history, subagent (async), the agy built-in edit_file, and the
question (ask_user). **Only tested:** owner MCP calls and the generic rule, call_mcp_tool, generate_image, the
workspace bot tools, Claude's tools, the calm none line (desktop unit test plus vector), every iOS rendering (unit
tests only; no iOS live check, because of disk space). The live instance was stopped (`dev-instance.sh stop all`)
and its launchd job removed.

## Open

- **send_message / reply_message keep no message text.** Their text is in `content`, a forbidden name by the
  brief's rule. The owner may want the first ~200 chars. That needs a decision on whether `content` stays forbidden
  for messages.
- Generic MCP rule residual risk (see above): a short secret under an innocent name. `maxKeys: 0` turns it off.
- iOS tests not re-run after `f356e9b7` (cap numbers only); no iOS live check.
- The `exec` typed command stays uncut, but Claude's `Bash` (an unknown call) is capped at 4000. They are
  consistent in what they keep, not in the cap.
- My simulator `tool-kept-ios` (02458580-8831-48E7-900F-92F10BA1C433) is left for cleanup. Also left: my
  `target/tool-kept` (logs, plist, screenshots), `target/package` (an APFS clone of round 4's runtime) and the dev
  data under `~/.cypher-development/local-*-tool-kept`.

## Where the brief was wrong

- "The iOS twin uses other wording": iOS had **no** such line. It never expanded a non-script tool chip. It only
  decoded the 5 `KEPT_INPUT` fields to name chips (`RenderToolCall.keptInputField`). Rendering kept input on iOS
  needed a new expandable chip body.
- "100 rows": the catalogue has **101**.
- "The chip's detail field must always be one of the kept fields": before this change most rows' detail fields
  were never kept, so their chips (ask_user, request_permission, goals, every workspace tool, …) went blank once the
  doc was the source. Several detail names also never matched the runtime's spelling: the `edit`/`write`/`read`
  rows say `path`, but Claude sends `file_path` and agy sends `Path`. The `from` aliases fix that.
- "Typed ToolCall variants (Bash/Read/Write/Edit/WebFetch/…)": Claude's Bash, Write, Edit, Grep and LS reach the doc
  as **unknown** calls, not typed ones. Only Read, Glob, WebSearch, WebFetch and TodoWrite are typed by the Claude
  driver. So those rows needed real `keep` entries.
- "all `mcp_cypher_*` … are Unknown or Mcp": agy's `mcp_cypher_bash/read/write/edit/grep/find/ls` decode to typed
  calls (`piTypedCall`), as on Pi.
- The shared vector `tool-kinds-v1.json` pinned `call_mcp_tool`'s chip detail as "" (the old behaviour). It now names
  the server.
- Disk: the brief's 8.9 GB went to 2.3–2.5 GB during the iOS test run. After that I deleted my own iOS derived data
  and `target/debug`; 2.0 GB free at the end. clippy alone took 1.4 GB.

## Follow-ups 2026-12-11

The owner decided four follow-ups. Commits: `b3f5ad08` (table, proto, doc, desktop, vector) and `fdb39c20` (iOS,
regenerated catalogue copy). Rows in the full table above for `exec`, `bash`, `send_message` and `reply_message` are
superseded by this section.

1. **send_message / reply_message keep up to 200 chars of their message.** The rule is in the table: each of the two
   rows has `"allow": ["content"]` and a `{"field": "content", "label": "Message", "cap": 200}` spec (send_message also
   reads agy's `Message`, from agy's tool listing in `pi-runtime/agy-driver/fixtures/agy-1.5.25-tools.json`).
   `content` stays in `kept.forbidden`. `keep_fields_allowing` (proto) lets a spec read a forbidden name only when its
   row's `allow` lists it. `no_row_keeps_a_forbidden_field` now proves: exactly these two rows have an `allow`, it is
   exactly `["content"]`, an allowed spec is text capped ≤ 200, and with no allowance a `content` spec keeps nothing
   (Write, write_file, Edit and memory calls carrying `content`/`Content` keep none of it).
2. **Generic MCP args summary unchanged.** `kept.args` and every MCP case's `kept` in the vector are byte-identical.
   The one visible MCP change comes from point 3: the `Server` line is not shown again when the chip header already
   shows the server.
3. **An expanded row does not repeat its header.** This is one generic rule, with no Edit branch: a kept line whose
   text equals the chip header's detail (`tool_chip_content`, one line) is left out of the expansion. It lives in proto
   (`header_shows`, `shown_lines`), and iOS mirrors it as `headerShows`/`shownLines`. **Deviation from the brief:** the
   line is left out only when it is at most `kept.headerChars` = **80** chars. The header cuts a longer value with an
   ellipsis (desktop at the end, iOS in the middle), so hiding it would make a long single-line Bash command or a long
   path unreadable. When everything kept is in the header, the row has no input block (desktop `call_block` → `None`,
   iOS chip not expandable for its input); "No details kept" stays only for calls that kept nothing. On desktop the
   rule also covers typed calls: a short single-line `exec` command, and a Pi `editFile` path, no longer repeat in the
   expansion. Vector: a `shown` field on 20 cases (Question, Agent, Path, Command, Server, Reason, … lines the header
   already shows).
4. **One cap for commands: `kept.caps.command` = 2000 chars.** A spec's `cap` may name a shared cap. Both `command`
   rows (typed `exec`, Claude's `Bash`) say `"cap": "command"`, and the doc cuts the typed exec command
   (`kept_typed`, called from `sanitize_tool_call`). `every_command_shares_one_cap` checks that every row in the
   `command` group names it and that both cut at the same length. **Why 2000:** the desktop expansion shows at most
   24 lines × 80 columns ≈ 1920 chars before its counted tail, so text past ~2000 was never visible. Realistic commands
   (pipelines, a heredoc commit message) fit. Longer ones are almost always heredocs that write a file body, which is
   bulk the table already refuses for Write. The cap halves Bash's old 4000 worst case and bounds `exec`, which was
   uncut. Codemode scripts stay at 8000 (their own row).

New vector cases (`tool-kept-input-v1.json`, 31 → 37): send_message 252 → 200 chars, agy send_message
(Recipient/Message), reply_message 252 → 200 chars, Claude Write with `content` keeps only its path, an Edit path
longer than 80 chars stays in the expansion, Bash and typed exec of 2114 chars both cut to the same 2000. The
existing Edit, Bash and MCP cases carry `shown`.

Size: a message call keeps up to +200 chars (×1–3 bytes in UTF-8). The command worst case drops from 4000 (Bash) or
unbounded (exec) to 2000.

| Suite | Result |
|---|---|
| cypher-proto lib | 161 passed, 0 failed |
| cypher-doc lib | 152 passed, 0 failed |
| cypher-ui lib, `transcript` filter | 184 passed, 0 failed |
| cypher-ui lib (full) | 1373 passed, 0 failed, 1 ignored |
| cypher-harness lib / cypher-engine lib | 121 passed / 544 passed, 2 ignored, 0 failed |
| iOS CypherTests (own simulator 8384068B-6BC4-49C8-8FCF-AFCA31B2081C, iPhone 17, iOS 27.2) | 911 executed, 4 skipped, 0 failures; ToolKeptInputTests 5/5, ToolCatalogueTests 6/6, ToolKindsChipTests 3/3 |
| cargo fmt --check (proto, doc, ui) | clean |
| clippy --all-targets -D warnings (proto, doc, ui) | clean |
| swift-format lint --strict (the 5 touched Swift files) | clean |

New tests: proto `every_command_shares_one_cap`, `header_shows_only_short_equal_details`, the extended
`no_row_keeps_a_forbidden_field`, and the `shown` check in `kept_lines_vectors`. Desktop `kept_input_vector_shown_lines`
(drives every Unknown/MCP vector case through `call_block`) and `expansion_does_not_repeat_the_header`. iOS
`testAnEditDoesNotRepeatItsHeadersPath`, `testAMessageToolShowsItsKeptMessage`, and the `shown`/expandability check in
`testKeptCallsReadAsTheVectorsLines`. Updated desktop expectations: ask_user, subagent, MCP and tool_search no longer
repeat their header.

**Not verified:**
- **No live on-screen check**, desktop or iOS. Nothing was built into a Dev App or seen on a screen.
- agy's `Message` spelling comes from the tool-listing fixture, not from a live agy call.
- Engine `it` and node suites were not run (no TS changed).
- One shared `headerChars` (80) serves both clients, but the iPhone header is narrower (~35–45 chars, middle-truncated).
  A path of 45–80 chars is therefore shown only middle-truncated on the phone and is no longer repeated in the
  expansion. If that bothers the owner, lower `headerChars`; it is one number in the table.

## 2026-12-11, header-repeat rule

Branch `cypher/kept-input-header` (stacked on `cypher/tool-kept-input` @ `b1c5c6f3`), commit only, nothing pushed.

**Problem.** Follow-up 3 above left a kept line out of the expansion when it equals the header's detail and is at
most `kept.headerChars` = 80 chars. An iPhone header holds far fewer chars than that, so a 40–80-char path or
command was shown only middle-truncated in the header and never below it: the full value was not visible on the
phone at all.

**The rule now (one rule, both clients, in the table).** A kept line is left out only when it equals the header's
detail **and that header shows the detail whole, uncut by its ellipsis, at the current width**. A detail the header
cuts is always repeated below it. How a client knows "whole":

- **iOS measures.** `ToolChipRow` compares the width SwiftUI gives the detail `Text` with the width of an unseen
  uncut copy (`onGeometryChange` on both); cut ⇔ the copy is wider. The answer is per row and per width, so a 61-char
  path is repeated on an iPhone in portrait and not on an iPad. Until its first layout the row uses its width class's
  budget from the table (`compact`). The answer is stable: a cut detail makes the chip expandable, its chevron only
  narrows the detail further; a whole one removes the chevron, which only widens it.
- **Desktop uses its char budget.** Desktop rows (and their invocation blocks) are built once, cached by
  fingerprint and sized analytically, independent of the pane's width, so measuring the gpui header per paint was
  not practical. The desktop keeps the budget it had, 80 chars (`kept.headerChars.desktop`).
- **The table:** `kept.headerChars` is now a map of header width classes, `{"desktop": 80, "compact": 36}`
  (`protocol/vectors/tool-display-v1.json`, `about` text updated). `compact` is an iPhone in portrait.

Code: proto `header_whole(call, chars)`, `header_shows(call, text, whole)`, `shown_lines(call, whole)`,
`KeptRules::header_chars(class)`, `DESKTOP_HEADER`/`COMPACT_HEADER` (`crates/proto/src/view/tool_kept.rs`); desktop
`header_whole` in `crates/ui/src/transcript/rows/tools.rs` (used by `kept_text` and `call_block`); iOS
`headerWhole(chars:)`, `headerWhole(widthClass:)`, `headerShows(_:headerWhole:)`, `shownLines(headerWhole:)`,
`opensOntoKeptInput(headerWhole:)` (`apps/ios/Cypher/Transcript/ToolKeptInput.swift`), `Kept.headerChars` map +
`headerBudget(_:)` (`ToolCatalogue.swift`), the measurement in `ToolChipRow` (`TranscriptRowViews.swift`), and the
regenerated `ToolCatalogue+Data.swift`.

**Vector** (`protocol/vectors/tool-kept-input-v1.json`, 37 → 40 cases): `shown` is now per width class,
`{"desktop": [...], "compact": [...]}` (the 20 existing `shown` values were all ≤ 24 chars, so both classes equal the
old value). New cases: a 61-char Claude Edit path (desktop: no block; compact: `Path` repeated), a 49-char agy
`edit_file` path (same), a 48-char Bash command with a description (desktop: only `Description`; compact: `Command`
and `Description`). Short value: the existing Edit `/w/b.rs` and agy `/w/a.rs` cases (not repeated on either). Long
value: the existing 93-char Edit path case (repeated on both, cap unchanged). The command cap
(`kept.caps.command` = 2000) is unchanged.

**Why measure on iOS and not just lower the number.** One smaller shared number would be wrong for the iPad, for
landscape, for long labels ("Searched history" leaves fewer chars than "Edit") and for Dynamic Type. The row's own
layout already knows whether SwiftUI cut the text, so the phone asks it. Measured on the simulator (iPhone 17,
iOS 27.2) with the transcript's 16 pt sides: an Edit header holds **36 chars** of a path whole at 393 pt and **37 at
402 pt**. `compact` = 36 is that measurement. `testTheCompactBudgetIsWithinWhatAPhoneHeaderShows` fails if the
budget ever claims more than a 393/402 pt header really shows.

**Tests.**

| Suite | Result |
|---|---|
| cypher-proto lib | 161 passed, 0 failed (`header_shows_only_short_equal_details` replaced by `header_shows_only_equal_details_it_shows_whole`; `kept_lines_vectors` checks `shown` at every width class, for the kept and the raw call) |
| cypher-doc lib | 152 passed, 0 failed (reads the same vector) |
| cypher-ui lib (full) | 1373 passed, 0 failed, 1 ignored (`kept_input_vector_shown_lines` drives every Unknown/MCP case through `call_block` at the `desktop` class, the three new cases included) |
| iOS targeted (own simulator `5B60E279-3331-4EB2-9F96-3DF596E5461D`, iPhone 17, iOS 27.2): ToolKeptInputTests, ToolChipHeaderFitTests, ToolCatalogueTests, ToolKindsChipTests, ToolCatalogueSnapshots | 19 executed, 0 failures |
| iOS CypherTests (full, same simulator, test-without-building) | 915 executed, 5 skipped (4 as before + the new snapshot test without its env var), 0 failures |
| cargo fmt --check (proto, doc, ui) | clean |
| clippy --all-targets -D warnings (proto, doc, ui) | clean |
| swift-format lint --strict (the 6 touched Swift files, the regenerated data file included, + the new test file) | clean |

New iOS tests: `testAPathThePhoneHeaderCutsIsRepeatedBelowIt` (61-char path: cut at `compact`, whole at `desktop`, exact
boundaries of both budgets), `ToolChipHeaderFitTests.testAPhoneHeaderCutsAPathTheDesktopShowsWhole` (the real
`ToolChipRow` in a window: the 61-char path is cut at 393, 402 and 440 pt, `/w/a.rs` is whole, the same path is
whole at 1024 pt), `testTheCompactBudgetIsWithinWhatAPhoneHeaderShows`, and `testKeptCallsReadAsTheVectorsLines` now
checks `shown` and the chip's expandability at both width classes.

**Seen vs tested only.**
- **Seen (rendered, not the running app):** `ToolCatalogueSnapshots.testAPhoneRowRepeatsWhatItsHeaderCuts` renders
  the real `ToolGroupView` in a 402 pt window on the simulator. Screenshot:
  `target/kept-input-header/ios-header-cut-repeated.png` in this worktree. The 61-char Edit path shows as
  `/Users/someone/D…oto/src/view/mod.rs` in the header and in full under **Path** below it. The 48-char Bash command is
  cut in the header and repeated under **Command**, above its **Description**. The short `/w/a.rs` Edit has no chevron
  and no body, even though the test asked for it to be open.
- **Tested only:** everything on the desktop (no Dev App built or looked at for this change; desktop behaviour is
  unchanged at 80 chars), the iPad/landscape answer (measured in a 1024 pt test window, not seen), Dynamic Type sizes,
  and the running iOS app with a real chat.

**Open / left.**
- **iOS typed rows are not covered, and never were.** Pi's and agy's built-ins decode to *typed* calls (`exec`,
  `readFile`, `editFile`, `search`, …). On iOS a typed chip is not expandable at all (`opensOntoKeptInput` is only for
  MCP/extension calls), and a typed file row's header shows only the last two path components. So a long Pi command or
  path is still not fully visible on the phone. Making typed iOS chips open onto their full value under the same rule
  is a UX change (new chevrons on typed rows), so it is left for the owner to decide. On the desktop, typed rows already
  expand onto their full value.
- **Desktop narrow panes.** The desktop still uses a fixed 80-char budget, so in a narrow transcript pane a 50–80-char
  value can be cut in the header and still not repeated. Measuring there would need width-dependent row building (rows
  are cached by fingerprint and sized analytically). I did not measure how many chars a desktop header really holds.
- **One-frame fallback.** Before its first layout an iOS row uses `compact` = 36. On a 375 pt phone (≈ 33 chars), a
  34–36-char value is hidden for one layout pass, until the measurement adds its chevron. On an iPad, a 37+-char value
  shows a chevron for one pass, until the measurement removes it. Not seen on screen.
- The old "Not verified" bullet above (one shared 80 for both clients) is resolved by this section.
- My simulator `kept-input-header-ios` (`5B60E279-3331-4EB2-9F96-3DF596E5461D`): deleted at the end. Left in this worktree:
  `target/ios-unit-tests` (iOS derived data), `target/debug` (cargo), `target/kept-input-header/` (the screenshot).

**Where the brief was wrong.**
- "The full value is never visible on iPhone": true for MCP/extension rows (Claude's Bash/Edit/Write, agy's
  `edit_file`, the Cypher workspace tools), which this fixes. It was already true, for every length, for typed rows
  (see Open). Those are not caused by the 80-char rule, and this change does not touch them.
- "An iPhone tool-row header fits only ~35–45 characters": measured 36–37 for an Edit path on 393–402 pt. Fewer with a
  longer label.
