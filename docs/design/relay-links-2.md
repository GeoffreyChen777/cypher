# "Couldn't load models" on the phone after the runtime refactor

Investigation note, 2026-11-30 (step 1 of the phone-send plan: diagnosis only, no fix).
Branch `cypher/phone-send-fix` from `main` @ `3b5cf110`.

## 1. Symptom

In the end-to-end encryption live test (`cypher/e2e` @ `268780cc`, that branch's e2e-chats
design note, §13 "Step 5: verification", item 2) the iOS simulator's composer showed **"Couldn't load
models"** with Send disabled, in an encrypted chat and in a plaintext control chat alike,
while the desktop's own `ListModels` answered. Earlier live rigs on the refactor branch
(runtime phase 3 step 5, commands step 5b) had sent from iOS without trouble.

"Couldn't load models" is `SessionConnectionPhase.catalogFailure(.unavailable)`
(`apps/ios/Cypher/Session/SessionConnectionIndicator.swift:30`): `RemotePiCatalog.load` maps
**any** error from `ListHarnesses` → `ListModels` to `.unavailable`
(`apps/ios/Cypher/Models/HarnessCatalog.swift:299`). Until the catalog loads, the composer
can't pick a model and Send stays disabled.

## 2. Cause

The phone isn't the problem, and neither is the relay. The cause is the **host's Pi model
discovery** on a host whose Pi has **no provider of its own**. That is the default setup for
someone who only uses their Claude subscription, and it is the setup of the e2e rig.

1. The refactor moved the Claude subscription's models out of Pi (`31fa0b28`, `c9c8fe94`,
   [Runtimes](runtimes.md) §15.14). The host now lists the Claude runtime's own
   `claude-driver/models.json` as `claude-bridge/<id>` next to Pi's catalog
   (`crates/engine/src/registry.rs:430-453`). With it, `pi-claude-bridge` stopped being an
   expected Pi provider (`crates/harness/src/pi/models.rs:79-104`; 0.4.10 inserted
   `"claude-bridge"` when that package was enabled). On a host without NewAPI gateways,
   Devin or API-key providers, Pi's own catalog is now **empty** and nothing is expected.
2. Pi discovery has no way to finish on an empty catalog that nobody expects.
   - The early returns need a non-empty catalog (`crates/harness/src/pi/discovery.rs:110-123`).
   - So the probe polls until its deadline: Pi's first answer plus `model_catalog_wait`, 8 s
     (`discovery.rs:89-90`, `crates/harness/src/pi.rs:262`).
   - Then it returns `get_state`'s model as a fallback with `from_catalog: false`
     (`discovery.rs:126-133`). On these hosts that model is an `unknown/unknown` row.
   - That fallback is never cached (`crates/harness/src/pi.rs:399`).

   So **every** `ListModels` spawns a fresh Pi child and costs Pi's start plus 8 s:
   **9.3–10.0 s**, on every call.
3. The outer bound is `wait + 2 s` from the start of the probe (`discovery.rs:141`), but the
   inner deadline counts from Pi's first answer. When Pi takes more than about 2 s to answer
   `get_state`, which happens on a loaded Mac, the outer bound fires first. Nothing has been
   listed, so the call fails with **`harness protocol error: model discovery timed out`**
   (`discovery.rs:155`) at about 10.03 s.
4. `HarnessRegistry::list_models` propagates Pi's error (`registry.rs:434`, `?`), so the whole
   `ListModels` fails. The Claude rows, which were ready, are dropped with it. The
   engine answers with the error (`crates/engine/src/rpc.rs:782-785`), and the phone shows
   "Couldn't load models". Retry runs the same race again.

So whether a load fails depends on machine load. The normal path already takes about 9.7 s,
right against a 10 s cliff. Fifty-nine host-side `ListModels` calls on `main`, timed with a
temporary diagnostic (§4): min 9,280 ms, median 9,722 ms, max 10,038 ms. Five failed, all
at 10,025–10,038 ms with "model discovery timed out". On the phone, 6 of the first 12 chat
opens failed while the Mac was busy (Xcode and cargo builds, other sessions); 0 of 19 failed
later on a quieter Mac. The e2e rig ran two desktop engines, two UIs, real Claude turns,
wrangler and two simulators, so it was almost always over the cliff.

The earlier refactor rigs that sent fine gave Pi a provider. `dev-engine-runtime-commands`
and `dev-engine-runtime-refactor` both have a `models.json` (the mock LM), so Pi's catalog
was non-empty, the probe stopped once the catalog held steady for 2 s, and the result was
cached. The e2e rig's host `dev-engine-e2e-a` has no `models.json` and no NewAPI provider,
which is the same situation as this rig.

## 3. Hypotheses refuted

| Hypothesis | Verdict | Evidence |
|---|---|---|
| The link watch (3 s quiet → `ListHarnesses` probe → 4 s) tears the link because the probe waits behind the slow `ListModels` on the same conn | **Refuted** | The host spawns a task per request (`crates/rpc/src/server.rs:65`), so a slow call never holds up the next one. The diagnostic log shows the phone's probes answered in 0 ms while `ListModels` ran (`ListHarnesses id=4/5 elapsed_ms=0` during `ListModels id=3 elapsed_ms=9997`). The phone's log stream (subsystem `ai.mvp-lab*`, debug) never shows the watch's "stopped answering" warning. The phone shows the failure about 9–10 s after the chat opens, not at 7 s |
| Noise / sealed session stranding after a host re-join | **Refuted** | Each rig host joined once (`device-room: host connected` ×1), with no refusals, no `sealed frame …` and no silence-lease lines. My phones were unpaired (plaintext links) and failed the same way the paired e2e phone did (4× `secure session open … member=true` in `dev-engine-e2e-a`'s log) |
| E2E's plaintext-link refusal (`PlaintextLink`, `chat_content`) | **Refuted** | `ListHarnesses`, `ListModels` and `ListCommands` aren't `chat_content` on `cypher/e2e` (`crates/rpc/src/lib.rs` there, lines 573, 632, 641). `main`, which has no `PlaintextLink`, fails the same way |
| The iOS build (52 vs `main` vs `e2e`) | **No effect** | The catalog path (`listPiModels`, the 20 s `ListModels` deadline, the link watch) is identical in all three. Each build failed against a `main` or `e2e` host, and each worked against the 0.4.10 host (§4) |
| The local Edge / the Worker | **No effect** | All three hosts used the same local Edge (main's Worker). `GET /device/<id>/status` gave `{"hostConnected":true,"hostSockets":1}` for each. The 0.4.10 host on that same Edge always worked |
| Two desktops vs one, receive-only flag | **No effect** | This rig ran one engine per ref, with no UI and no receive-only device, and reproduced the failure |

The variable that flips the result is **whether the host's Pi has a catalog of its own**.
In the 0.4.10 setup, `pi-claude-bridge` gives Pi a catalog: the first call takes 3.8 s and
every later call 0.01 s, cached. In the refactored setup Pi has none: every call takes 9.3–10 s
and some fail.

## 4. Reproduction and evidence

**Rig.** One local `wrangler dev` (main's Worker, port 27691, `AUTH_MODE=dev`) and three dev
engines in dev mode with `CYPHER_HARNESS=mock`, none of them with a UI:

| Engine | Build | Pi Runtime |
|---|---|---|
| `phone-send-main` | `3b5cf110` | refactored 1.5.2.6 (copy of the `runtime-final` package: `claude-driver/`, no bridge) |
| `phone-send-e2e` | `268780cc` | refactored 1.5.2.6 (same package) |
| `phone-send-0410` | `cypher-macos-v0.4.10-b1` | pre-refactor 1.5.2.6 (`runtime-stage` package, same plugin pins as the installed app's 1.5.2.6, `pi-claude-bridge` enabled by default) |

Each engine installed its Runtime through `InstallPi` and got one project and one plaintext
Pi chat on `claude-bridge/claude-haiku-4-5`. Two new simulators: `phone-send-main`
(5E2EE3A4) ran the `main` app and later the `e2e` app, and `phone-send-b52` (25181D86) ran
build 52, built from its tag by the e2e rig. Both were driven by `ScreenshotRigUITests`.
The phones were signed in as the same dev user and **not paired**. Nothing was actually
sent: the evidence is whether Send turns on after typing "hello". Sending a real Haiku turn
was skipped on purpose.

**Host timings (`ListModels {harness:"pi"}` over IPC unless noted):**

| Host | Calls | Result |
|---|---|---|
| 0.4.10 + its Runtime | 6 | first 3.77 s, then 0.01 s ×5 (cached); 17 rows, all `claude-bridge` |
| `main` | 9 (3 rounds) | 9.2–9.7 s or **error at 10.05 s**: 3 of 9 `model discovery timed out`; 18 rows = 17 Claude + `unknown/unknown` |
| `main`, forwarded over the relay from the 0.4.10 engine (`targetDeviceId`) | 11 | 9.4–10.1 s each, all succeeded on a quiet Mac |
| `e2e` | 6 | first: **error at 10.04 s**, then 9.2–9.3 s ×5 |
| `main` with the temporary per-request timing log (§2 numbers), phone plus 1–2 local listers | 59 | min 9,280, median 9,722, max 10,038 ms; 5 errors at 10,025–10,038 ms |

`ListHarnesses` and `ListCommands` (cached after the first call) answer within 0–11 ms on
every host.

**Phone results** (dumps and shots in `~/.cypher-development/phone-send/shots/`):

| Phone app | Host | Result |
|---|---|---|
| `main` | `main` | Fails intermittently. "Couldn't load models", Send disabled: `main1-reason`, `main3-a-reason`, `main4-a-tap`, `t-a-09` (failure already shown about 9 s after opening; "Connecting" at 5 s), `p-a-10`. Later opens worked: `main3-b/c`, `main4-b/c`, `t-b-*`, `d-*`, `e-*`, `f-*`, `g-*` (19 in a row once the Mac was quieter) |
| build 52 | `main` | **Failed 2/2**: `b52-main-a`, `b52-main-b` (model chip shows the raw `claude-bridge/claude-haiku-4-5`, the `arrow.up` Send button is `Disabled`) |
| build 52 | 0.4.10 | **Works 2/2**: `b52-base-a`, `b52-base-b` (chip "Claude Haiku 4.5 (latest) · Low", Send enabled after typing) |
| `main` | 0.4.10 | **Works**: `t-c-typed` |
| `e2e` | `e2e` | Fails intermittently: `e2e-b` failed, `e2e-a` and `e2e-c` worked |
| `e2e` | 0.4.10 | **Works**: `e2e-base` |

**The notice's reason was not read on the phone.** Tapping the "Couldn't load models"
button, both by label and by position, never brought up the "Connection details" alert in
the UI-test rig. This rig and the e2e rig (`catalog-reason`) behaved the same. So the
phone's own reason string is **inferred, not seen**. What it rests on:

- The failure appears about 9–10 s after opening.
- The phone never logs a link-watch teardown.
- The host's only `ListModels` failures in the whole run were `harness protocol error:
  model discovery timed out` at 10.03–10.09 s.

The alert not opening may be a rig artefact. The alert is attached inside a
`TimelineView(.periodic(…, by: 1))` (`SessionConnectionIndicator.swift:69`, `:101`), which
re-renders every second. Check it on a device (§7).

**Repro tests** (marked, added with this note): `crates/harness/tests/pi.rs`
`repro_relay_links_2_providerless_pi_waits_out_every_listing` and
`repro_relay_links_2_providerless_pi_with_a_slow_start_fails_the_listing`, with two new
markers in `crates/harness/tests/fixtures/fake-pi.sh` (`.no-models`, `.slow-start`). They pinned
the behaviour as found: a provider-less Pi waits out the whole wait on every call, isn't
cached, and fails with "model discovery timed out" when its first answer comes later than the
outer bound's 2 s of slack. §8 turned them into regression tests. `cargo test -p
cypher-harness --test pi`: 70 passed.

## 5. Affected combinations

| Host (desktop + Runtime) | Phone | Affected? |
|---|---|---|
| 0.4.10 + Runtime 1.5.2.6 (shipped) | build 52 (shipped) | **No** (seen) |
| 0.4.10 + Runtime 1.5.2.6 | next iOS build (`main`'s app) | **No** (seen with `main`'s and `e2e`'s app) |
| next desktop (`main`, 0.4.11) + refactored Runtime | build 52 | **Yes**, when the host's Pi has no provider of its own (seen) |
| next desktop + refactored Runtime | next iOS build | **Yes**, same condition (seen) |
| `cypher/e2e` (on top of `main`) | any | **Yes**, same code (seen) |

What exposes a host is its configuration, not the client. Exposed: a Claude-subscription-only
host with no NewAPI gateway, no Devin sign-in and no Pi `models.json` or API-key provider.
That is the likely set-up for a new user. A host whose Pi expects a provider (a NewAPI
gateway) returns as soon as that provider's models appear and caches them, so it is **not**
affected. This is inferred from the code, not run: the rig couldn't give Pi a provider
without writing under `pi-runtime/agent/`.

The desktop UI on an exposed host has the same problem, since it calls the same `ListModels`
over IPC: every picker load takes about 10 s, and some fail. `CatalogRetries` retries. Not
checked in the desktop UI itself.

**Does the rig alone cause it?** No. The rig only made it likely: it had no Pi provider, and
it loaded the Mac. The provider-less configuration is realistic, and the about 9.7 s cost per
call is there even when nothing fails. **This blocks the next release** (0.4.11 with the
refactored Runtime): every phone and every desktop picker on a Claude-only host waits about
10 s per load and sometimes fails with "Couldn't load models".

Also seen on such hosts: the catalog gains an `unknown/unknown` row (Pi's `get_state`
fallback).

## 6. Proposed fix (by mechanism)

1. **An empty catalog that Pi confirms is a catalog.** The probe needs a definitive "Pi's
   catalog is complete" signal instead of guessing from the providers it expects. Either ask Pi
   for the awaited list (`getAvailable()`, which `--list-models` already awaits; the RPC
   `get_available_models` returns the un-awaited snapshot), or, failing that, let the
   stability rule apply to an empty snapshot when nothing is expected. Cache the result,
   empty included, until `invalidate_discovery`, which already runs on a Runtime swap and on
   provider and package changes. Only the `get_state` fallback stays uncached, and it should
   not add an `unknown/unknown` row.
2. **One origin for both bounds.** Count the inner deadline and the outer bound from the
   same instant, both from spawn or both from the first answer. Then a slow start can't
   turn a finished probe into an error. When the bound passes with nothing listed, return
   an empty catalog and never `model discovery timed out` for a Pi that answered.
3. **One discovery at a time per harness.** Concurrent `ListModels` calls (phone, desktop
   pickers, titles, subagent settings) should share one in-flight probe instead of each
   spawning a Pi child. Today N callers mean N Pi starts, which is exactly the load that
   pushes starts past the bound.
4. **No runtime's failure hides another's rows.** `HarnessRegistry::list_models` should list
   Pi and the Claude runtime concurrently and return what each produced. It already does the
   reverse: the Claude list never fails Pi's (`registry.rs:440-443`). A per-source status in
   the reply would let clients say "Pi models couldn't load" without blanking the Claude
   ones. Today the Claude rows also wait for the whole Pi probe.
5. Tests: flip the two repro tests. Add an engine test that a failing Pi discovery still
   lists the Claude runtime's rows. Add a timing test that a provider-less host's second
   `ListModels` answers from the cache.

None of this needs a client change. Shipped build 52 recovers as soon as the host answers
promptly.

## 7. Not checked / open

- The phone's own reason text (the alert never opened in the rig, §4). Check on a real
  device that tapping the notice opens "Connection details". If it doesn't there either,
  build 49's "tap for the real reason" is broken.
- A host with a NewAPI gateway or another Pi provider on `main`, which the code says is
  unaffected.
- The desktop UI's pickers on an exposed host, which the IPC timings suggest are affected.
- Paired (Noise) phones in this rig. The e2e rig's paired phone failed the same way.
- The `e2e` host ran against main's Worker. `apps/edge/src/device` doesn't differ between
  the refs.
- A real send. Send was checked for being enabled only, with no turn run.
- iOS 0.4.10 / build 51: the iOS catalog code is the same as in build 52.

## 8. Fix (2026-11-30)

Step 2 of the phone-send plan, on `cypher/phone-send-fix` (`b9e4f78b`), carried into
`cypher/e2e`. All four parts of §6, by mechanism; nothing names a provider or "no providers".

1. **An empty catalog Pi holds steady is its answer.** With no provider expected, the probe
   settles once the snapshot has gone `MODEL_CATALOG_STABLE` (2 s) without growing, counted
   from the first snapshot, empty or not (`crates/harness/src/pi/discovery.rs:123`). Pi's RPC
   has no "catalog complete" signal: `get_available_models` returns the un-awaited snapshot and
   nothing else reports the refresh. Every settled answer is cached, an empty one included
   (`DiscoveredModels::from_catalog`), until `invalidate_discovery`. Only a probe cut short
   with nothing listed falls back to `get_state`'s model, uncached
   (`discovery.rs:180`). That fallback no longer offers Pi's own placeholder: `unknown/unknown`
   is filtered by the same `concrete_model` rule the run path uses
   (`crates/harness/src/pi/models.rs:137`). With a provider expected and missing, the
   behaviour is unchanged: poll until the wait, then keep what was listed.
2. **One origin for both limits.** The wait's deadline and the outer bound (wait +
   `MODEL_DISCOVERY_SLACK`) both count from the spawn (`discovery.rs:70-74`). A Pi that
   answered `get_state` is never "model discovery timed out": past the bound it returns what it
   read, uncached unless it listed something (`discovery.rs:141`). Only a Pi that never answers
   within the bound is still an error.
3. **One discovery at a time.** `PiHarness::models` (`crates/harness/src/pi.rs:432`) takes a
   per-harness turn (`discovery_turn`); callers that waited while a probe ran share its answer,
   error included, instead of starting their own Pi (`ModelDiscovery`, `pi.rs:256`). An
   `invalidate_discovery` during a probe bumps an epoch: that probe caches nothing and answers no
   caller that waited past the invalidation.
4. **No runtime hides another's rows.** `HarnessRegistry::list_models`
   (`crates/engine/src/registry.rs:437`) lists Pi and the Claude runtime concurrently
   (`futures::join!`). When Pi fails and the Claude runtime has rows, the reply is those rows
   and Pi's error is logged (`registry.rs:469`). The reply stays a bare model list, since a
   status field would break every shipped client's decoder, so the failure is visible only in
   the host log. With no rows at all, Pi's error is the answer, as before.

**Tests.** Failing before the fix, passing after (`crates/harness/tests/pi.rs`):
`providerless_pi_settles_on_its_empty_catalog_and_caches_it` (the first repro: one Pi, empty,
under the wait, cached until invalidated), `providerless_pi_with_a_slow_start_still_lists`
(the second repro: a first answer 2.5 s after spawn was "model discovery timed out"),
`pis_placeholder_model_is_never_listed`, `concurrent_listings_share_one_discovery` (4 callers
started 4 Pis). New, passing: `a_probe_begun_before_an_invalidation_caches_nothing`. Engine
(`crates/engine/src/registry.rs`): `a_failing_pi_listing_keeps_the_claude_runtimes_rows` and
`pi_and_the_claude_runtime_list_concurrently` failed before the fix (the error dropped the
Claude rows; 805 ms for two 400 ms listings) and pass after. Fake Pi markers `.count-starts`
and `.placeholder-model` (`crates/harness/tests/fixtures/fake-pi.sh`). Suites on
`cypher/phone-send-fix`: harness 115 + 20 + 6 + 73 + 1; engine lib 507; engine `it` 404, plus
7 pty and sign-in tests that fail only in the agent sandbox and pass outside it; fmt and
workspace clippy clean. After the merge into `cypher/e2e`: harness the same, engine lib 512,
`it` 421 + 1 (`bots::topics::a_blocked_goal_in_a_plan_session_needs_the_owner` failed once in
the full run and passed alone 3/3), clippy clean.

**Live** (step 1's rig, no Pi provider on either host, screenshots and dumps in
`~/.cypher-development/phone-send/shots/`):

| Check | Result |
|---|---|
| `ListModels` on the fixed `main` host | **Seen**: 3.43 s, then 0.01–0.02 s ×5 (cached); 17 Claude rows, no `unknown/unknown`. Before: 9.2–10.0 s every call, some failed |
| Same on the merged `cypher/e2e` host | **Seen**: 4.32 s, then 0.01–0.02 s ×3 |
| `main`'s app sends in a plaintext chat | **Seen**: chip "Claude Haiku 4.5 (latest) · Low", Send enabled after typing, sent, reply "pong" (`fix-main-a-typed`, `fix-main-a`) |
| Build 52 on the fixed `main` host | **Seen**: in a fresh Pi chat the catalog loads and Send is enabled, 2/2 (`fix-b52-c-typed`, `fix-b52-d-typed`). Not sent |
| `e2e`'s app, paired, in an **encrypted** chat on the merged `e2e` host | **Seen**: encryption set up on the host, phone paired (`fix-e2e-paired`; the host handed it the key), chat "Encrypted phone send" (`encryption: on`, room `e2e1`), Send enabled, sent over a secure session (`member=true`), reply "pong" (`fix-e2e-enc-typed`, `fix-e2e-enc`). That is e2e-chats §13 step 5, item 2's missing half |
| Desktop 0.4.10's pickers against the fixed host | **Tested only**: the wire shape of `ListModels` is unchanged |
| Concurrent callers sharing one probe | **Tested only**: the live hosts were already cached after the first call |

**Seen, not this fix's.** Build 52 shows the plaintext chat that `main`'s app had just sent in
as "Read-only session · iOS supports Pi" with the raw chip `claude-haiku-4-5`
(`fix-b52-a-typed`). The first turn on a `claude-bridge` model ran on the Claude runtime and
made it a `claude-code` chat. Build 52 predates `Chat.isControllable`
([Runtimes](runtimes.md) §15.10), so a shipped phone can't send to any Claude chat once it
has run on a refactored host. That is a release question for 0.4.11, not a catalog one.
