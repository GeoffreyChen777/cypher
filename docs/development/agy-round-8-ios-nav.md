# agy round 8 — the iOS navigation flake on PR #115

Branch `cypher/agy-round-8-ios-nav` (from `cypher/agy-round-8` @ `460b04ab`, the head of PR #115), commit only.
Ran 2026-12-13, 21:02–22:30 UTC, unattended, on the Mac mini. Model answering: `PI_MODEL=claude-opus-5-5`. Fix commit:
`a8cd453e`; this report is the commit after it.

## The failure

CI run 49157733186, attempts 1 and 2, job "Test (iOS)": `NavigationChromeTests.testSessionTitlesStayOutOfBackButtonGroupAcrossAnimatedPushAndPop`

- `NavigationChromeTests.swift:73`: "Timed out waiting for the navigation to settle" after `withAnimation { driver.path.removeLast() }`,
- `TestSupport.swift:97` (`window.rootViewController = nil` in `HostedWindow.close()`): `caught error: "InvalidTransition { phase: idle targetPhase: failed(deinit) }"`,
- in both attempts SwiftUI logged `Update NavigationRequestObserver tried to update multiple times per frame` and
  `Update NavigationAuthority bound path tried to update multiple times per frame` just before the 30 s wait ran out.

CI ran it on Xcode 27.1 with an **iPhone Duo** simulator on the iOS 27.2 runtime `24B91016s` (`iOS-27-2-iPhone19-4`):
`scripts/ci/ios-unit-tests.sh` takes the first iPhone of the reverse-sorted runtimes, and that runtime sorts first.

## Reproduction

All local runs: Xcode **27.2** (27B52), not CI's 27.1; my own simulator `ios-nav-repro` (iPhone Duo, the same
`24B91016s` runtime as CI), created with `simctl create` and used by UDID only. The test alone, with `-only-testing` and
`-test-iterations`, built with CI's flags (`scripts/ci/ios-unit-tests.sh`), into `target/ios-nav/dd-*`.

The Mac mini was **not idle** at any point: other sessions kept the load average between 12 and 141 on 8 cores
(sampled 21:17 39, 21:20 141, 21:23 12, 21:36 20, 21:55 98). So I did not add `yes` load of my own; every run below
counts as "under load", and there is no idle figure.

| code | runs | failed |
|---|---|---|
| main `585199ac` (exported with `git archive`; `git worktree add` is refused in the sandbox) | 30 | **0** |
| main `585199ac`, again (22:07–22:17, load average 4–73) | 100 | **7** |
| branch `460b04ab` | 10 + 30 | **1 + 1** |
| branch + failure message that names the state | 40 | **3** |
| branch + temporary trace (`NSLog` in views, `_printChanges`) | 40 | **1** |
| branch + temporary per-frame stack trace (`CADisplayLink`) | 40 | **1** |

Branch: **7 of 160** (4.4 %). Main: **7 of 130** (5.4 %). Every local failure, on main and on the branch, had CI's
exact signature (both warnings, the timeout at the pop, line 73, `InvalidTransition { phase: idle targetPhase:
failed(deinit) }` at close).

**The branch does not change the failure rate** as far as these runs can tell: main fails it as often under the same
load. CI's 2 of 2 on the branch (while main's last iOS runs passed: 49088584249, 48890858140, 48839954235, …) is
therefore not explained by the branch's code; at ~5 % per run under load, two failures in a row would need a
loaded runner (the CI log shows this test's push and pop taking seconds). F3-2 in
The flaky-test census on the unmerged `cypher/no-flakes` branch counts 4 earlier CI failures of this test on main-line runs
(2026-11-21 → 12-05). This is that flake, unchanged. So, per the brief, its root is fixed anyway.

## Bisect: nothing to bisect

Main fails at the branch's rate (7 of 100 against 7 of 160), so no branch commit is the cause, and a bisect would
only measure noise: at ~5 %, 40 runs per step call a bad commit clean 13–17 % of the time, on a machine whose load
changed 10× between steps. I traced the failure to its mechanism instead (below). It is a race in how "the push is
done" was decided, present on main.

## Mechanism

1. The failure message, extended to report state (`describe` in `NavigationChromeTests.swift`), always said:
   `path [space("space-cypher")], 3 controllers, transition none`. So SwiftUI had applied the pop to the **path**, while
   UIKit still held **three** controllers, and no transition ran. The pop was dropped, and nothing retries it: path and
   stack stay apart for good, so the wait could never end, however long.

2. A per-frame trace (`CADisplayLink`, temporary) of a failing run (iteration 2, 21:33:03–05):

   ```
   03.704 path = [space]                                 (test)
   03.863 path = [space, chat("chat-tabs")]              (test, withAnimation)
   04.580 SessionView body (first)   04.724 SessionView onAppear, composer catalog load starts
   04.816 "push settled": count 3, transitionCoordinator nil   → test pops
   04.833 [Invalid Configuration] NavigationRequestObserver / NavigationAuthority bound path: multiple times per frame
   05.037 frame: count 3, coordinator nil, the pushed view NOT in the window
   05.351 frame: count 3, coordinator nil, pushed view in the window  — and it stays there
   ```

   In passing runs the frames always showed `count 3, coordinator present` before `count 3, coordinator nil`, and the
   test popped about 0.85 s after `onAppear`. In the failing run it popped 0.09 s after `onAppear`, at a moment when
   UIKit held the pushed controller but **had not started its transition**: no coordinator yet, the pushed view not
   yet in the window. The test's settle condition, `viewControllers.count == 3 && transitionCoordinator == nil`, is
   true in that gap too. A pop written into the gap is dropped by SwiftUI (the two warnings), and the pending push
   transition is left in `phase: idle` until `HostedWindow.close()` frees it (`InvalidTransition … failed(deinit)`).

3. The gap is real UIKit behaviour, and it can be shown without SwiftUI: on a `UINavigationController` that has not
   shown its root yet, `pushViewController(_:animated: true)` takes the controller at once (`viewControllers.count ==
   2`) but **defers** the transition: no `transitionCoordinator`, the pushed view not in the window, until a later
   layout pass starts it (the new test below; 3 of 3 runs). The no-display-link window in the trace (03.70–05.03,
   with the main thread busy under load) is consistent with the stack not yet having shown the `space` screen when the
   test pushed again. A 1 ms poller never saw the gap in 32 ordinary pushes on main or on the branch: it only opens
   when the main thread is late.

4. **Product code relied on the same wrong signal.** `NavigationProbe.transitioning`
   (`apps/ios/Cypher/Home/HomeRows.swift:313`) was `controller?.transitionCoordinator != nil`, and HomeView's
   notification route (`apps/ios/Cypher/Home/HomeView.swift:557`, `scheduleNotificationNavigation`) waits on it before it writes the path —
   documented as "a path replaced mid-transition is undefined". A notification tap landing while a push is taken but
   not started (on launch from a notification, or on a busy phone right after a push) passed that wait and could hit
   the same drop: the screen stays where it was while the path says otherwise. Not seen by a user so far (no report);
   found by reading the code that this test mirrors.

## The fix

One rule, in product code, used by the product and by every test that waits for a stack
(`apps/ios/Cypher/Home/HomeRows.swift`):

```swift
extension UINavigationController {
    /// Whether a push or pop is under way: animating (a transition
    /// coordinator, an interactive back swipe included), or accepted and not
    /// yet started. …
    var isBetweenScreens: Bool {
        if transitionCoordinator != nil { return true }
        guard let top = topViewController, let container = viewIfLoaded else { return false }
        return top.viewIfLoaded?.isDescendant(of: container) != true
    }
}
```

A stack is on a screen when there is no coordinator **and** its top controller's view is inside the stack's own view.
A taken, not started push (or pop) has a top controller whose view UIKit has not inserted yet. The check is against
the navigation controller's view, not the window, so a stack under a full-screen cover (out of the window, top view
still inside it) does not count as moving.

- `NavigationProbe.transitioning` now reads `isBetweenScreens`, so the notification route waits out a taken, not
  started transition too (still bounded by its 3 s cap). The comment on `HomeView.navigation` says so.
- Tests: `NavigationChromeTests` and `NotificationNavigationTests` wait for `!nav.isBetweenScreens` wherever they
  waited for `transitionCoordinator == nil` (11 places: 5 and 6). This is the same wait, with no longer timeout, no retry and no
  sleep. Before, it accepted a state the stack was not in.
- The settle failure message now names the state (`path …, N controllers, animating | accepted, not started | on
  screen`), so a recurrence says where it stuck.

## Tests

| test | before the fix | after |
|---|---|---|
| `NavigationChromeTests.testAPushUIKitHasTakenButNotStartedIsStillUnderWay` (new; plain UIKit, deterministic) | **3 of 3 failed** with `NavigationProbe.transitioning` on the old coordinator-only signal ("A notification route must wait it out too") | 3 of 3 passed |
| `testSessionTitlesStayOutOfBackButtonGroupAcrossAnimatedPushAndPop` | branch 7 of 160, main 7 of 130 failed (table above) | **0 of 120** (20 at load average ~80–100, then 100 with 12 `yes` burners of mine at load average 28–139) |
| `NavigationChromeTests` (3 tests) × 20, then × 100 under added load | — | 60 of 60, then **300 of 300** passed |
| `NotificationNavigationTests` (4 tests) × 10 | — | 40 of 40 passed (per-test times as in CI: 1.4–7.9 s) |

SwiftUI's `NavigationAuthority bound path tried to update multiple times per frame` warning appeared 7 times in main's
100 runs (once per failure) and **0 times** in the 300 runs after the fix.

The new test pins the premise as well as the rule: it asserts that a deferred push has **no** coordinator. A later
UIKit that creates one at once would fail that line, and the comment beside it explains why it was there.

I found no SwiftUI-level test that loses the pop deterministically. The drop needs the test's poll to run inside
UIKit's gap, which only a late main thread opens.

## Gates (at the final head)

- `xcrun swift-format lint --strict --recursive --parallel apps/ios/Cypher apps/ios/CypherTests apps/ios/CypherUITests`
  (as CI runs it): clean, after the last edit.
- **iOS CypherTests, full**, on the final build (22:24 UTC): **951 tests, 6 skipped, 0 failures**. An earlier full run
  (before a comment-only edit) also passed: 951/6/0.
- Session, composer and notification suites (33 classes: `AntigravityTests` … `SubagentsTests`, `SessionWindowTests`,
  every class under `CypherTests/Session`, `Composer`, `Notifications`): **215 tests, 0 failures**.
- `NavigationChromeTests` × 100 under load and `NotificationNavigationTests` × 10: table above.

Every gate ran on Xcode 27.2 and my own iPhone Duo simulator (iOS 27.2, `24B91016s`), built with CI's flags.

## What was NOT verified

- **Xcode 27.2 here, CI pins 27.1** (`.xcode-version`: 27.1 27A9275; only 27.2 is installed on the Mac mini). The
  simulator runtime was CI's (`24B91016s`, iPhone Duo). **Only CI can confirm** the job is green now.
- **Why CI failed 2 of 2 on this branch** is not established. Locally the branch is no worse than main (above). The
  branch does add main-thread work to a session's first appearance: the composer's catalog
  (`AppModel.listChatModels`) waits on a second main-actor task for Antigravity models and spans 0.4–0.55 s of it in
  the trace. That could widen the gap on a slow runner, but nothing measured here shows it. The fix doesn't depend
  on it: with the wait on the right state, how long the gap lasts no longer matters.
- No idle-machine figure (the machine was never idle; see the load samples).
- The product scenario (a notification route landing in a taken, not started push) is found by reading the code. It
  was not reproduced on a device.
- I did not check the bisect candidates one by one (see "Bisect").

## Where the brief was wrong

- "Make a test fail deterministically before the fix … fix it at the root in product code": the lost pop itself is
  SwiftUI's, and the flake's root is the test's wait. But the product's notification route waited on the same wrong
  signal, so the fix is in product code (`isBetweenScreens`, `NavigationProbe.transitioning`), and the deterministic test
  is of that rule, at the UIKit level. It is not a SwiftUI repro of the lost pop.
- "If idle doesn't reproduce, try under CPU load": there was no idle; other work held the load average at 12–141, and
  the branch reproduced (4.4 %) without load of mine.
- "main's recent iOS runs pass it" / "bisect the branch's iOS commits to the change that makes the pop fail": main
  fails it locally as often as the branch (7 of 100 under load). No branch change makes the pop fail. The flake is
  F3-2, unchanged, and CI's 2 of 2 on the branch was not caused by the branch's code.
- `git worktree add` into this worktree's `target/` is refused by the sandbox (it writes the main repository's
  `.git/worktrees`), so main was exported with `git archive 585199ac` instead.

## Cleanup

Simulator `ios-nav-repro` (`49B29D8D-A3DC-440B-8B7E-439F9FB4482A`): **deleted** (`simctl delete`, by UDID). No other
simulator was touched. Derived data and the main export under `target/ios-nav/` were removed (the disk was down to 1.7 GB
free), apart from the Swift packages' `.git` folders, which the sandbox won't delete (a few MB). Every log named above
stays in `target/ios-nav/` (ignored): `run-main-100.log`, `run-branch-*.log`, `run-diag-*.log`, `fail1.txt`/`fail2.txt`
(the failing traces), `run-before.log`, `gate-*.log`, `ci-a1.log`/`ci-a2.log`. The temporary trace code was never committed;
its test file is kept as `target/ios-nav/NavigationChromeTests.diag.swift`.
