# Permission fixes, 2026-12 (branch `cypher/permission-card-2`)

Source: the owner's audit of the installed app's permission log, 2026-12-09 19:00 → 12-11 19:08
(553 rows; read-only copies only: `audit.jsonl`, `prompted.json`, `denied.json` and the Chinese
analysis `permission-review-2026-12-11.md`). Base: origin/main `a9933ba7`. Commit only; nothing
pushed. Item 7 (agy unknown tools) belongs to another branch and was not touched.

Commits:

- `ee9c3409` — runtime fixes for items 1, 2, 3 (card text), 4, 5, 8 + tests + regenerated
  `protocol/vectors/permission-card-v1.json`.
- `b258a1be` — item 6 wording (bash tool guideline + its registration fixture, the dev-app skill,
  `docs/design/permission-control.md`), design-doc notes for items 1–2.
- `dfd52db9` — item 3: the Runtime keeps the last "no working reviewing model" for Settings.
- `2f29a7ff` — item 3: engine `PiPermissionStatus.reviewer` + desktop Settings line.
- `dca62e7b` — item 3: iOS Settings line + decode test.
- this report (the commit after `dca62e7b`).

Failing first: all six new runtime tests (items 1, 2, 3, 4, 5, 8) were run against an export of
`a9933ba7` with only the new test files copied in; all six fail there and pass on the branch. For
items 1, 2, 4 and 5 I also watched the test fail in the tree before writing the fix; for items 3
and 8 the test was written right after the fix and the failing-first run is the export run.

## Item 1 — double prompt after request_permission

**Root cause.** `authorize` (file tools) asked the floor (`gate`, `floor.ts` row
`permission-system`) before it looked at grants. For a permission-system file the floor holds
whatever grant exists, so the owner's own "Allow for this task" from the `request_permission`
card (stored as a user task grant on exactly that path) was never consulted: the write asked
again. `fileGrant` already knew that grant (and `assert` honoured it), only the gate didn't.

**Fix.** `pi-runtime/policy/core.ts`: `ownerSystemGrant(path)` (a grant the owner gave, write,
no pattern, listing exactly that path) and `systemFloorPath(capability, path)`, which returns no
permission-system subject when the owner granted exactly that write. Used by `authorize` and the
Full-access file check. A folder grant, a rule, a read grant or a reviewing-model approval never
stands in. Bash lines (`cp X settings.json`) are not covered by a file-tool grant (unchanged; the
audit's double prompts were both request_permission → `write`).

**Test.** `extensions/cypher-permissions.test.mjs` "fixes 2026-12 item 1": the grant covers the
write (no card, no model); another file of the permission system still asks; a read grant does
not cover a write.

## Item 2 — permission-system floor over every instance

**Root cause.** `DEFAULT_PERMISSION_SYSTEM` listed `~/.cypher*/pi-runtime/agent/…` and
`~/.cypher*/*/pi-runtime/agent/…` (permissions, settings, models, extensions, sessions, audit,
cypher-permissions) — every instance's — although `DEFAULT_PROTECTED` and the `DEFAULT_SELF`
comment already said another instance's files are only guarded ("protected": reviewing model).
So a task configuring its own dev instance always hit the owner-only floor.

**Fix.** `pi-runtime/policy/config.ts`: the floor list now names only the installed app's
`~/.cypher/pi-runtime/agent/…` and `~/.cypher/pi-runtime/versions/*/extensions/cypher-permissions*`;
the running instance's agent dir comes from `permissionSystemPatterns(agentDir)` as before (incl.
`models.json`, so the reviewer-model config of the running instance stays on the floor), and the
running Runtime's own code from `SELF_EXTENSION`. Another instance's `models.json`,
`permission-audit.jsonl` and `sessions/**` were added to `DEFAULT_PROTECTED` (its permissions,
settings, extensions, cypher-permissions and versions were there already). Ownership: no new path
rule — a dev instance this task started goes to the reviewing model like any protected write
(which approves what the owner asked for); another chat's instance is additionally held by the
existing other-task rule when the ledger records that chat made it.

**Tests.** "fixes 2026-12 item 2" (another instance's settings/models/permissions: not the
permission system, guarded `protected`, no floor in `assess`, a file-tool write is decided by the
reviewing model without a card; the running instance's and the installed app's stay on the
floor). Updated: the existing floor test's "a folder grant never hands over the policy inside
it" now uses the running instance's agent dir (it used another instance's).

**Inferred, not verified:** that the reviewing model approves the owner's dev-instance config
edits in practice (it saw "the owner asked" in the audit's cases; not replayed live).

## Item 3 — reviewer failure shown as indecision

**Root cause.** `review()` returned `state: "unavailable"` for every failure (no model, sign-in,
timeout, error, unreadable answer) and `card.ts` had one sentence for that state: "The reviewing
model couldn't decide this time, so you decide." Nothing reported a broken reviewer anywhere else.

**Fix.**
- `core.ts`: `Review.cause` = `none | auth | timeout | error | unreadable`; set at each failure
  return. `auth` = `AUTH_FAILURE` or a new `QUOTA_FAILURE` (402/429/quota/rate limit/billing);
  `none` = no `ctx.complete`, or an error saying no model/provider is configured
  (`NO_MODEL_FAILURE`); `QUOTA_FAILURE` does not pause review the way a sign-in failure does.
  `reviewedCard` carries `cause` into the card facts.
- `card.ts`: `CardFacts.review.cause`; `REVIEW_REASONS` rows keyed `unavailable:<cause>`, en+zh;
  `REVIEW_CAUSES` lists them. A producer without `cause` still gets the old generic row.
- Settings: `core.ts` writes `lastFailure {at, cause, says}` into
  `<agentDir>/cypher-permissions/judge-health.json` (`REVIEW_FAILURE_SAYS`, one sentence per cause)
  whenever no reviewing model decided, and clears it on the next review that answered. The engine
  (`crates/engine/src/pi/permissions.rs` `reviewer_problem`) reads `lastFailure.says` into the new
  `PiPermissionStatus.reviewer` (optional, omitted when empty, so older clients are unaffected).
  Desktop (`crates/ui/src/settings/permissions.rs`, the status card) and iOS
  (`PermissionSettingsView.statusText`, `PermissionSnapshot.Status.reviewer`) append it to the
  "Permission control is on" text.

**Tests.** Card: "fixes 2026-12 item 3" in `extensions/cypher-permissions-card.test.mjs` (none, auth,
quota, error, unreadable, timeout each say why; none says "couldn't decide"; a model that chose
ask-user shows its own words). Health: "item 3: the last review …" in
`extensions/cypher-permissions-fixes-2026-12.test.mjs`. Engine:
`the_last_review_without_a_working_model_is_reported`. Vector row "outside delete … no reviewing
model answered" now carries `cause: "timeout"` and says "didn't answer in time". Existing card test
for "no reviewing model" updated to the new sentence.

**Not verified:** the Settings line on screen (desktop or iOS) — no Dev App restart or screenshot
was done in this step.

## Item 4 — stale ledger entry (ios-chat2-heal)

**Root cause.** `othersMade()` (core.ts) reads every other chat's append-only ledger and kept
every `create`/`start` entry forever; nothing ever checked that a `worktree`/`path` entry still
exists. A run-time operand of `rm` (`rm "$1"`, `rm $O` after `cd …`) can be handed "a worktree",
so chat `b6000df8…`'s entry for the long-removed `~/.cypher/worktrees/cypher/ios-chat2-heal` held
every such line on the other-task floor (deny 12-09 20:28, prompts 12-11 00:19 and 01:18). The
worktree is confirmed absent (listed `~/.cypher/worktrees/cypher/` with the file tool, read only).

**Fix.** `pi-runtime/policy/ledger.ts`: `ON_DISK_KINDS` (`path`, `worktree`) and `entryGone(entry)`
(`lstat` ENOENT/ENOTDIR; a dangling link still exists). `othersMade()` drops such entries on read
(cached 60 s as before), so every user of it (`otherTaskOf`, `notThisTask`) stops seeing them. The
owner's ledger file is not touched. Other kinds (branch, simulator, container…) are not checked —
no cheap existence probe; they still never expire (open).

**Tests.** "item 4" in the new file (control: an existing worktree of another chat still holds
`head … "$1" && rm "$1"`; a missing worktree/path holds nothing). The round-6 W3 test's fixture
named a sibling worktree it never created; it now creates it.

## Item 5 — push labels without git facts

**Root cause.** `risk.ts` `gitPushDanger`: `if (!branch || !git) return "pushes to a branch it
cannot tell"` — the missing facts (`git === undefined`: a scratch worktree, an agy cwd) won even
when the refspec spelled the branch.

**Fix.** Without facts: a literal `CONVENTIONAL_DEFAULTS` name (`main`, `master`) or a protected
target's name → `publishes to <branch>`; any other named branch → `pushes to <branch>, in a
repository Cypher can't read to check whose branch it is` (still a danger, for the reviewing
model). `src:dst`, `HEAD:dst`, `refs/heads/x` already normalise via `normalRefspec`. Only `HEAD`
without facts and run-time words keep the "cannot tell"/"known only when it runs" wording.

**Test.** "item 5": `git push origin main`, `-u origin main`, `HEAD:main`, `refs/heads/main`,
`feature:refs/heads/main`, `master` → publishes; `cypher/sync-fixes` in four spellings → named,
danger; `prod` → protected; `HEAD` and bare `git push` unchanged; with facts unchanged.

## Item 6 — "dangerous commands always ask"

Behaviour unchanged. Wording fixed where it was wrong:
- `pi-runtime/tools/checked-tools.ts` bash guideline (and its byte-compared fixture
  `tools/fixtures/pi-registrations-4e75fcf9.json`): dangerous commands "go to the reviewing model
  too, which approves one only when the user clearly asked for it in recent turns; otherwise the
  user is asked. A secret leaving this machine or a change to the permission system always asks
  the user."
- `.agents/skills/cypher-dev-app/SKILL.md`, `docs/design/permission-control.md` (header).

Checked and left as they are (already right, or about the floor / command rules, not dangers):
desktop Settings Escalate text ("the reviewing model decides the rest, dangerous ones once. A
secret leaving this machine always asks you"), desktop Settings permission-system line, iOS
"Always asks" (a command rule's label), `judge.ts` (the floor), card "This always asks." (shown
only for floor rows), `core.ts` ownerRule "is set to always ask", release notes (history). No
Rust engine prompt said it (grep of crates/engine, crates/harness, crates/proto, claude-driver,
agy-driver found none). No vector carried the wrong rule.

## Item 8 — owner-words match too literal

**Root cause.** `card.ts` `ownerLine`: `match = consent ? "covered" : facts.owner.checked ?
"not-mentioned" : "unknown"`, where `checked` only means the code's literal scan of the owner's
words ran and found no consent. So any card with owner words and no literal match said "It doesn't
ask for this …", including floor cards and asks where no reviewing model judged intent.

**Fix.** "not-mentioned" only when the reviewing model asked (`review.state === "asked"`) on a
concern that means "the owner didn't ask for that" — the rows of `judge.ts` `CONCERN_TABLE` with
`answeredByConsent` (destroys-data, outside-audience, installed-app, system-change). Otherwise the
quote is shown with no judgement ("unknown"). "covered" unchanged.

**Tests.** "fixes 2026-12 item 8" (no reviewing model → unknown and no "doesn't ask for" line;
a `secret` concern → not "not-mentioned"; an `outside-audience` ask → "not-mentioned"). Four
existing card tests and four vector rows changed from "not-mentioned" to "unknown" (the secret
upload floor row, the permission-system row, the network row, the sensitive read with a `secret`
note); the row whose reviewer asked on `destroys-data` keeps "not-mentioned".

## Gates (all on the final tree, 2026-12-11 20:45–21:00 UTC)

| Gate | Result |
|---|---|
| `cd pi-runtime && npm test` (incl. every permission suite and the new file) | 659 tests, 659 pass, 0 fail |
| Staged: `extensions/cypher-permissions.staged.test.mjs`, `tools/policy-calls.staged.test.mjs`, `tools/pi-registrations.staged.test.mjs`, `tools/command-templates.staged.test.mjs` | 24 tests, 24 pass |
| `cargo test -p cypher-proto` (incl. `tests/permission_card_vectors.rs`) | 185 pass, 0 fail |
| `cargo test -p cypher-harness --lib` (Pi/Claude/mock vector-card tests) | 118 pass, 0 fail |
| `cargo test -p cypher-engine --lib` (incl. the new `pi::permissions` test, `bots::work::coordinate` vector card) | 546 pass, 0 fail, 2 ignored |
| `cargo test -p cypher-engine --test it child_bridge` (the vector card through the subagent bridge) | 24 pass, 0 fail |
| `cargo test -p cypher-ui --lib` (incl. composer permission-card vectors, Settings) | 1361 pass, 0 fail, 1 ignored |
| `cargo fmt --check` (engine, ui, proto, harness) | clean |
| `cargo clippy -p cypher-engine -p cypher-ui --all-targets -- -D warnings` | clean (only the usual future-incompat note for `block`, `proc-macro-error2`) |
| `swift-format lint --strict` on the three touched Swift files | clean |
| iOS on this task's own simulator `permission-card-2-ios` (UDID `6288D850-B749-4719-95CA-45BA3FD86CC3`, created for this step): `-only-testing:CypherTests/PermissionCardVectorTests -only-testing:CypherTests/PermissionStatusReviewerTests` | 9 tests, 0 failures (TEST SUCCEEDED) |

How the staged suites ran: a runtime package was cloned with `cp -c -R` from an existing built
package (`cypher-pi-runtime-1.5.2.8-macos-arm64` in the antigravity-fixes session's scratch) into
this session's scratch, and every `policy/`, `tools/`, `extensions/`, `claude-driver/`, `features/`
file this tree also has was copied over it (plus `model-service.mjs`); `scripts/package-pi-runtime.sh`
was not run. The permission staged suite starts Landstrip's Seatbelt sandbox, which cannot start
inside the agent's own sandbox (9 of 17 failed there with `SANDBOX_SETUP_FAILED`, and 4 still
failed with `HOME` pointed at `/private/tmp`, where `/tmp` counts as scratch); it passed 24/24 when
run outside the sandbox with the real `HOME` (one escalated command, approved by the reviewing
model). Not run: the full iOS test suite, the full engine `it` binary, the agy/claude-driver
staged suites (untouched code).

## Facts in the brief that turned out wrong

- Item 2: it is not only `permissionSystemPatterns` that adds `models.json` —
  `DEFAULT_PERMISSION_SYSTEM` itself listed `~/.cypher*/*/pi-runtime/agent/models.json` (and
  every other agent file) for every instance. And `DEFAULT_PROTECTED` plus the `DEFAULT_SELF`
  comment already said another instance's files are only guarded; the floor list contradicted them.
- Item 2: "use the existing ownership facts (the ledger … for worktrees, dev instances)". The ledger
  has no dev-instance kind (`entities.ts` `ENTITY_KINDS`: repo … path, worktree, process, …): an
  instance is known only as a `path` a command of the chat created or a `process` it started. So
  the fix needs no ownership lookup: own and unrecorded instances go to the reviewing model as
  protected writes; another chat's recorded instance stays on the existing other-task rule.
- Item 3: the evidence for "reviewing model failed" in the brief's period is in agy-desktop's audit
  log, which is not among the copies I was given. The installed app's copy has 27 "The reviewing
  model failed" rows, all from 2026-10-17 (26 `OAuth session expired`, 1 with no message) — none in
  12-09..11. So the "7 failures in agy-desktop" were not checked by me, and I could not tell which
  cause they had (the one bare "failed." would now read "failed with an error").
- Item 6: "engine prompts in Rust" and "Settings text on desktop and iOS" did not carry the wrong
  claim: no Rust prompt mentions it, the desktop Escalate text already says "the reviewing model
  decides the rest, dangerous ones once", and iOS says nothing about dangers. The false statement
  was in the bash tool's guideline (`checked-tools.ts`, the text agents see), the dev-app skill and
  the design doc's summary.
- Item 4: the brief's example command (`… head … > x && rm $O …`) is not what makes the match by
  itself: in a line where `O=…` is assigned with a plain `;`, `rm $O` is read literally and holds
  nothing; it is the `cd X && O=…; … rm $O` shape (and any `rm "$1"`, `rm $(…)`) that leaves a
  run-time operand. The stale entry's mechanism (no existence check, no expiry) is as described.

## Not done / open

- Bash writes into a permission-system file (`cp X <agentDir>/settings.json`) are not covered by a
  file-tool grant from `request_permission` (item 1 covers the file tools only, which is what the
  audit showed). With item 2 the dev-instance cases no longer reach the floor at all.
- Ledger entries of kinds without a place on disk (branch, simulator, container, process …) still
  never expire (item 4 drops only `path`/`worktree`).
- The Settings line and the new card sentences were not looked at on screen; the Dev App was not
  rebuilt/restarted in this step (the brief said not to touch running dev instances).
- `REVIEW_FAILURE_SAYS` (Settings) is English only, like the Settings pages; the card rows are en+zh.
- This task's simulator `permission-card-2-ios` (UDID `6288D850-B749-4719-95CA-45BA3FD86CC3`)
  and this worktree's `target/` (cold build, several GB) are left for cleanup.

## Notes for the card-redesign step

- Card text: `pi-runtime/policy/card.ts` — `permissionCard(facts)` (pure), `REVIEW_REASONS`
  (now keyed `state` and `state:cause`), `FLOOR_REASONS`, `ownerLine`/`ownerSentence` (item 8
  rule). Facts are gathered in `core.ts` `elevateCard` / `lineCard`; review facts come from
  `reviewedCard = { state, concern?, cause?, note }` at the two ask sites.
- Reviewer-unavailable cause: `core.ts` `Review.cause` → `CardFacts.review.cause` (not on the
  wire payload: the card carries only the rendered text and `review` state). If the redesign wants
  clients to style a broken reviewer differently, add `reviewCause` to `PermissionCard` and to
  `permission-card-v1.json` on both sides.
- Settings status: `judge-health.json` `lastFailure` → engine `PiPermissionStatus.reviewer`
  (`reviewer_problem`) → desktop status card / iOS `statusText`. The sentences live in
  `core.ts` `REVIEW_FAILURE_SAYS` (English only; the Settings pages are English).
