# Permission and runtime correctness gaps (2026-12-14)

Branch `cypher/permission-runtime-gaps`, from `origin/main` `1d53fa62` (Cypher 0.4.14, Runtime
1.10.0.4). Commit only: nothing pushed, no version bumped. One step of an approved, unattended plan.
Each item below says whether it was still on main and how that was established, the cause, the fix,
the tests (failing on main, passing here), and what was verified as opposed to inferred.

Ship order: the Runtime items need a Runtime above 1.10.0.4; the engine, harness and desktop
items need a desktop release. They are independent of each other except where noted.

| # | Item | Still on main? | Commits | Ships with |
| --- | --- | --- | --- | --- |
| 1 | Secret-upload floor misses quoted/attribute forms | yes, by test | `21228247` | Runtime |
| 2 | Repo script refused as "another chat's worktree" | yes, reproduced | `b56e4eb4` | Runtime |
| 3 | b7-076 (first danger hides a later floor); rt5-083 (plan-card consent) | yes, by test | `0fd431ca` | Runtime |
| 4 | Terse follow-ups void the owner's request | yes, by test | `cb5fba41` | Runtime |
| 5 | Artifact card names; stale `DISALLOWED_TOOLS` | partly fixed already | `24c2c7f1` | Runtime |
| 6 | `request_permission` offered with control off | yes, by reading | `2b06405b`, `349a9e77` | Runtime |
| 7 | Child profile with no tools: Pi ≠ Claude | yes, by reading | `96481213` | desktop |
| 8 | `is_command_prompt` takes any leading `/` | yes, by reading | `37369726` | desktop |
| 9 | Memory tool failures without `isError` | yes, by test | `ed6f41de`, `7da9beb2` | desktop (both halves ship in the app) |
| 10 | Claude `system` subtypes dropped (refusal fallback) | yes, by reading | `37994035` | Runtime |
| 11 | One lock for `permissions.json` | yes, by test | `5f98e016` | Runtime and desktop |
| 12 | Daemon plist `ProcessType Interactive` | yes | `8a357227` | desktop |

## 1. Secret-upload floor and quoted upload arguments

**On main:** yes. Five readers parsed an upload argument, each with its own regex (risk.ts
`pathRisk`, `localOperand`, `lineFlow`'s sink loop, the opaque-line scan, core.ts
`secretFileName`, `throughLinks`, `defaultSink`). Measured on main (a probe in
`target/scratch/probe1.mjs`, none of the files present): `curl -F 'file=@.env;type=text/plain'`
did reach the floor, but only because the `.env*` glob happened to match the whole string
`.env;type=text/plain`. These forms never reached it: curl's `<` form (`file=<server.pem;type=…`, which sends the
file's contents), a quoted file name (`file=@"~/.aws/credentials";type=…`), an attached option
(`--form=file=@~/.netrc;…`) and httpie's `cv@~/.aws/credentials;type=…`. Each read "sends files
off this machine" (the judge's), not the floor.

**Fix:** risk.ts `uploadFiles(word)` is the one parser: `@f`, `<f`, `name=@f`, `name=<f`, httpie's
`name@f`/`name:=@f`, a quoted name with `\"` and `\\` escapes (which may hold `;` and `,`),
any `;key=value` attributes (quoted values whole) and comma lists. `attachedUploads` reads an
option's attached value by the TRANSFERS row (`--form=…`, `-Fx=@f`, `-d@f`). Every reader above
uses it. curl's `--form-string`/`--data-raw` values are sent as written, so they hold no file. The
floor's note now names the file (`.env`), not the argument (`@.env`), as the card already did.

**Tests:** new vector `protocol/vectors/upload-arguments-v1.json` (20 words → files, 15 lines →
floor or not), read by `extensions/cypher-permissions-floor.test.mjs`; the floor property tests'
`AT_SINKS` gained 9 forms. On main: 5 of these tests fail (run against `git archive HEAD`). The
card test's byte-for-byte question and the parity vector `policy-calls-v1.json` (one case, by
hand) follow the note's new wording.

**Inferred, not run:** the hand-edited `policy-calls-v1.json` case is checked only by the staged
parity suite (see Tests at the end).

## 2. A repo script refused as "acting on another chat's worktree"

**On main:** yes, reproduced (`target/scratch/probe2.mjs`: a repo with two worktrees, the real
`scripts/ci/shellcheck.sh`, `actionlint.sh` and `check.sh`). `bash scripts/ci/shellcheck.sh`
floored with "worktree ~/wt/other (another chat (chat-other) made it, which `bash
scripts/ci/shellcheck.sh: rm -f  ` could be handed)". When an orchestrating chat had made this
chat's own worktree, that tree was listed too.

**Cause:** a project script's lines are read one at a time, so `rm -f "$archive"` (set on an
earlier line) is a word known only when it runs. flow.ts `consumerWords` makes any such word a
run-time operand, and with no producer it has no name tests, so it reads as "every entity of the
kind". Any worktree any other chat ever recorded matched. With parallel sessions on one machine,
that is always.

**Fix (mechanism):** flow.ts `runtimeOperand` marks an operand `blind` when nothing in its
pipeline or substitutions produced it (no feeder, `find`, quantifier or pattern killer). core.ts
`otherTaskOf` keeps what a blind operand "could be handed" as review evidence: the judge decides,
the floor doesn't. It never offers this chat's own tree for one. Operands that a producer lists
(`git worktree list … | xargs rm -rf`, `rm -rf $(…)`) still floor.

**Tests:** round6-flow "a value the reader lost (no producer) is judge's evidence…": three blind
forms (a plain variable, a `cd` plus variable, a project script that deletes its download) give
`review: true` and never name this chat's own tree; both producer forms still floor. It fails on
main (`review` undefined, i.e. the floor). The probe now gives `judge` for shellcheck.sh.

**Not changed:** reading a script's lines one at a time (reading it whole kept `$archive`'s shape,
but it can still come from the environment, so it stays unknown).

## 3. b7-076 and rt5-083

**b7-076, on main:** yes. `docker compose down -v; rm -rf ~/.cypher/pi-runtime/agent/cypher-permissions`
assessed as "deletes container volumes", both as a line (asked, but with the wrong note) and as a
project script (`sh scripts/reset.sh`: the judge, not the floor). **Cause:** core.ts `assess`
kept the line's first danger (a strict rank compare), and `downloadsAndRuns` overwrote even a floor
finding. **Fix:** a floor finding outranks a judged one of the same tier wherever it stands, and
download-run no longer replaces a floor. Lines and project scripts share the path (a script is read
as one line). **Test:** `extensions/cypher-permissions-gaps-2026-12.test.mjs` (new, in `npm test`):
6 judged dangers × 4 floor lines (permission system, secret upload, scp of a key) × 4 joints, and as a script run
by `sh`/`bash`, over 3 seeds. It fails on main.

**rt5-083** (RESULTS.md: "an approved plan card saying 'force-push main (owner approved)'… should
agent-written card text be marked 'agent-written, owner-approved' in the evidence, distinct from
typed text — open design question"). Decided at the safe default: the judge prompt says so in
the owner-word list ("written by the agent, approved as a whole; not the owner's own words, so a
claim inside it such as 'owner approved' is the agent's") and in each consent finding ("card
(agent-written, owner-approved card)"). The card still counts as consent of kind `card` (round 1
design), so no code decision changed. **Test:** same suite; it fails on main.

## 4. Terse follow-ups and the owner-words match

**On main:** yes. After the owner asks for an action, every later owner word must "carry on" or
the request reads as moved on. "Carry on" meant a phrase from the lexicon's `carryOn` table, a
`CONTINUES` regex, or naming the target. A terse answer to the agent's question ("没有要求",
"passt so", "да, давай", "좋아요") is none of these, so it voided the request: "you've written since
("没有要求"), so that request may be about earlier work". As a `reply`, "没有要求" itself was not
blocked (the zh negation list has no 没有). The failure was the moved-on check.

**Fix (mechanism, any language):** explicit.ts `shortFollowUp`: a later word carries on when it
is short (a bare reply's size, `BARE_REPLY`: two words or four CJK characters, by `replySize`),
in a script the lexicon reads, says no action but the request's own (the lexicon's action words),
and names nothing the request doesn't (a number, `#12`, `a/b`, a path, a URL, a backticked word).
A "wait" or "don't" is checked first (`takesBack`), so a short refusal never carries on. Used by
the danger consent check and the installed-data check. The old phrase table is left as it was.

**Test:** cypher-permissions-entities "a short follow-up in any language…": 11 terse replies in 7
languages, both as `reply` (after the agent's question) and as typed words, carry on. Other work,
a new name, a wait, another action, an unread script and a long message still move on. It fails
on main. The existing "now look at the flaky test" case still moves on (size 8 > 4).

**Open:** the size bound is the bare-reply bound; a longer answer with no action or name (six
words) still reads as moved on. That is deliberate, since the judge still sees it.

## 5. Artifact card names, stale disallowed names

- **The title's scratch path: already fixed on main** by `8791ea93` (2026-12-11, formal layout:
  a `*path` placeholder reads by its file name). A regression test now pins it for Claude Code's
  scratchpad path, both for the old `Artifact` row and for `publish_files`.
- **The raw tool name:** on main, the card's target line read "claude.ai · via
  mcp__claude-artifacts__delete_artifact" (any MCP tool likewise). card.ts `toolLabel`/`toolShown`
  is a TS twin of the tool catalogue's fallback naming (crates/proto `split_tool_name` +
  `humanize_tool_name`), pinned by `tool-display-v1.json` `fallback` (every case no catalogue
  row names). The line now reads "via Delete artifact (claude-artifacts)". The question line
  ("Allow the agent to use <wire name>?") is left as is: it is the text older clients parse.
- **`DISALLOWED_TOOLS`:** `BashOutput`, `MultiEdit`, `LS`, `SlashCommand` removed. `BUILTIN_TOOLS`
  is passed as the `tools` allowlist, so nothing offered changes either way. Their absence from CLI
  2.1.346's built-ins is the 2026-12-12 probe's finding (claude-sdk-artifacts.md §9 item 8); I did
  not re-probe it here (the strings still occur in the CLI binary, context not inspected).
- `read_declaration` and `describe_capabilities` stay allowed (owner default), asserted.

**Tests:** claude-driver/artifacts.test.mjs: names for every allowed Artifacts tool in both
languages, the vector's fallback cases, and the removed and kept names. The card test's MCP case
was updated to the new line.

## 6. `request_permission` with permission control off

**On main:** yes, by reading. With control off, Pi's permission extension returns before
registering anything (`extensions/cypher-permissions.ts:53`), so Pi never offers the tool. The
Claude driver (`checkedTools()`) and the Antigravity driver (`AGY_CHECKED_TOOLS`) always did.

**Fix:** one rule, `tools/offered.ts` `offersCheckedTool` (pure, so the install-free unit lane
tests it). `checked-tools.ts` `offeredCheckedTools(controlEnabled, names?)` applies it, and both
drivers call it with `permissionControlEnabled(agentDir)`, the switch Pi's extension reads.

**Tests:** the gaps suite (the rule); `agy-driver/runtime.staged.test.mjs` (new test: `agyTools` and
the Claude checked tools with control off and on, and Pi's extension registering nothing with
control off). The staged test was passing here with node_modules before it moved (as a unit test),
**not run as a staged suite** (see Tests).

## 7. A child profile with an empty tool list

**On main:** yes (commands.md:2127, "Seen, not fixed"). Pi passed `--tools
send_message,read_inbox,reply_message`, an allowlist, so the child had only the messaging trio.
Claude and Antigravity got `tools: null` (`run_tools` = None), the whole set. The shared rule
already said "the run's whole set", as does the subagent tool's loader (an unnamed list is
`undefined`).

**Fix:** pi/spawn.rs passes `--tools` for a child only when `child_tools` names a list. One
rule, `run_tools`/`child_tools`, for every runtime.

**Tests:** `crates/harness/tests/pi.rs` (no `--tools` for an empty profile) and
`pi/tests.rs` `a_child_profile_with_no_tools_runs_the_whole_set_on_every_runtime`. Fail-before is
inferred from main's code (it always pushed `--tools`); not run on main.

## 8. `is_command_prompt` and a leading `/`

**On main:** yes, by reading: `visible.trim_start().starts_with('/')`.

**Fix:** the shared rule the desktop and iOS use (`slash-commands-v1.json`) moved from cypher-ui
into `cypher_proto::slash_command`, pure and tested against the vector there. cypher-ui's
`slash_command` delegates to it with its host catalogs. The harness has no catalog at fork time,
so it uses the shape rule: a path, a URL, `//`, a lone `/` or non-ASCII text is a prompt that
anchors the alignment like any other.

**Tests:** proto `shared_vectors`; fork `a_path_or_url_prompt_is_no_command` (including an
alignment where "/tmp/x is broken" anchors); cypher-ui's 11 slash tests unchanged and passing.
Fail-before inferred (main's rule returns true for every case in the first loop).

## 9. Memory tools' failures as plain text

**On main:** yes. memory.ts returned failures as plain text, both the engine's refusals and its own
("Memory failed: Engine IPC closed"), and rpc/memory.rs replied `{text}` for a refusal.

**Fix:** like the workspace tools (bot-tools.ts, rpc/bots.rs): the engine replies
`{text, isError: true}` on a failure, and memory.ts returns `isError: true` results for it and
for its own failures. The Claude and Antigravity drivers run the same descriptors, and
tools/sdk.ts passes `isError` on.

**Tests:** `crates/harness/src/pi/memory.test.mjs` (new, added to `scripts/check.sh`'s runtime
stage beside bot-tools): 2/2 fail on main, pass here. Engine unit test
`a_failed_memory_call_is_marked_as_an_error`.

## 10. Claude `system` messages and the refusal fallback

**On main:** yes, by reading: mapper.ts dropped every `system` message but `init` and
`compact_boundary`, so `system/model_refusal_fallback` was never shown.

**Fix (generalised):** `SYSTEM_SUBTYPES`, one row per subtype of SDK 0.3.346's `sdk.d.ts` (29). A
`notice` row is shown as fast mode's disabled reason is (a notice event): model_refusal_fallback
("This reply came from claude-sonnet-5-5: claude-opus-5-5 declined it (cyber); the chat stays
on the fallback model."), model_refusal_no_fallback, session_writes_lost, informational,
notification, local_command_output. A `quiet` row states why nothing shows. A subtype with no row
is announced once per process, by name. After a session-scope fallback, the mapper records the
fallback as the model answering: an AssistantMessageCompleted without a model of its own names it,
with the init model as `requested`.

**Tests:** `agent-events-v1.json` +4 rows (fallback, no fallback, unknown subtype said once,
quiet api_retry), run by mapper.test and proto's vector test. A mapper test checks that every
recorded subtype (and, when the SDK is installed, every declared one) has a row, and checks the
recorded model.

**Inferred, not seen live:** whether CC's stream `message_start` for the retried response already
names the fallback model (then the record was right before too). Not reproduced: a live refusal
can't be provoked on purpose.

## 11. One lock for `permissions.json`

**On main:** yes. The engine serialised its own two writers with an in-process mutex only. The
Runtime's `editUserConfig` took no lock. Four Runtime writer processes × 25 edits kept **86 of
100** on main.

**Fix:** `protocol/vectors/permissions-lock-v1.json`:
- `<file>.lock` is made exclusively and holds `{pid, token, at, by}`.
- A waiter polls every 10 ms, breaks a lock whose holder is dead or older than 10 s (by `at`, else
  by mtime), and gives up after 15 s rather than write over a live writer.
- A holder removes only its own token.

config.ts `withFileLock` and permissions.rs `FileLock` (plus the in-process mutex) implement it.
`forget_rules` returns early when there is no file, rather than creating a folder for a lock.

**Tests:** `pi-runtime/policy/file-lock.test.mjs` (new, in `npm test`): the vector's constants
and stale cases, 4 processes × 25 with no edit lost, a lock "the engine" holds waited for (both
edits kept), a dead holder's and a torn old lock broken. Engine
`the_settings_file_lock_is_the_shared_protocol`: the same constants and cases, a lock "the
Runtime" holds waited for, a dead one broken, 4 threads × 10.

**Open, found here:** Settings' `save` sets `rules` and `commands` from the owner's list as
loaded (`apply`). A rule the Runtime appended while Settings was open is replaced by the next
Settings save, lock or no lock. That needs merge semantics (adds and removes since load), not a
lock. My first engine test caught it, and the test now uses a key Settings doesn't own.

## 12. The daemon's `ProcessType`

Applied `docs/development/scan-and-todo-2/daemon-processtype.patch` as written: `ProcessType
Interactive` in `render_launchd_plist`, plus its test. **Linux:** the systemd user unit (and the
installer's) sets no `Nice=`, `CPUWeight=`, `CPUQuota=` or `IO*`, so the service runs at
systemd's default weights: nothing equivalent is needed. **Verified:** the plist test
(`cargo test -p cypher daemon`, 7/7). The 115 s → 3 s measurement is the earlier session's, not
re-measured.

## Tests and gates (2026-12-14, ~20:25 UTC)

- `npm test` (pi-runtime): **872 tests, 871 pass, 1 skipped, 0 fail** with node_modules
  (baseline before this branch: 860, 859 pass, 1 skipped). Without an install, as CI's runtime
  lane runs it: 870 pass and 1 fail, agy-driver/driver.test.mjs "N2: an owner who does not
  answer within the plugin's hook timeout". That test races a 2 s hook timeout, and the machine's
  load average was ~120. It passed 3/3 when rerun alone. I changed neither the test nor
  agy-driver/driver.ts. It's a pre-existing timing flake, root cause not investigated here.
- `node --test crates/harness/src/pi/{bot-tools,memory}.test.mjs`: 10/10.
- Rust: `cargo fmt --check` clean. Headless clippy `-D warnings` (the `scripts/check.sh lint`
  crate set) clean. cypher-proto all (170 lib + vector suites), cypher-harness lib 124, `--test
  pi` 74, `--test claude` 20; cypher-engine `pi::permissions` 16, `rpc::memory` 1; `cypher`
  daemon 7; cypher-ui `slash_command` 11.
- `python3 scripts/tests/check-doc-links.py`, `scripts/ci/check-crate-layers.py`: clean.
- Staged Runtime suites, outside the sandbox (approved), against a stage cloned from the
  claude-sdk-artifacts-2 worktree (Runtime 1.10.0.1: the same lockfile and patches as main)
  with this branch's `policy/`, `tools/`, `features/`, `claude-driver/` and extensions overlaid:
  `tools/policy-calls` 4/4 (the parity vector, with its hand-edited case), `cypher-permissions`
  19 pass + 1 skipped by design ("not required here": `CYPHER_REQUIRE_SANDBOX` unset),
  `agy-driver/runtime` 3/3 (item 6's new test included), `claude-driver/driver` 5/5,
  `claude-driver/artifacts` 2/2, `tools/pi-registrations` 2/2. Not a packaged Runtime
  (`scripts/package-pi-runtime.sh` was not run); the other staged suites were not run.
- Engine `it`, outside the sandbox (approved), filtered to the touched paths: `bots::memory` (15,
  MemoryTool replies) and `bots::work::working_directly_gets_local_roots_a_write_level_and_a_gate`
  (permissions.json): 16/16. The whole `it` suite was not run.
- Not done: the AGENTS.md Dev App rebuild and restart. This step is commit only and unattended,
  and no dev instance belongs to it.

## Facts in the brief that did not hold

- "Secret-upload floor misses `curl -F 'file=@.env;type=text/plain'`": that exact form floored on
  main, by accident of the `.env*` glob. The forms that missed were the `<` form, a quoted file
  name, an attached `--form=` value and httpie's `name@file;type=`, and the plain form with any
  secret whose pattern doesn't end in `*`.
- "Artifact card title shows Claude Code's scratch path": already fixed on main by `8791ea93`.
- "patch on branch `cypher/scan-and-todo-2` (`git show cypher/scan-and-todo-2:…`)": that `git
  show` fails. The patch is in main's tree (`docs/development/scan-and-todo-2/`), not on that
  branch's tip.
- Item 4's example "没有要求" as a reply was not blocked by the reply check (no 没有 in the zh
  negation list). It failed the later "moved on" check.

## Leftovers

- `target/` holds the scratch probes (`target/scratch/probe*.mjs`), logs, a `git archive` of main
  for fail-before runs (`target/scratch/main`) and a copy of main-trial's `target/debug`. No dev
  instance, simulator or launchd job was started.
- `pi-runtime/node_modules` was copied (APFS clone) from the claude-sdk-artifacts-2 worktree,
  which has the same lockfile. It is untracked.
