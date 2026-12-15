// Waits on events, never on time (docs/development/flaky-tests.md, F2-8).
//
// `progress()`: the test's fakes call `bump()` at every boundary they own (a frame written, a
// prompt pushed, an engine call answered, a sidecar entry appended, an SDK message consumed);
// `until(check, what)` checks again after each bump and returns as soon as `check()` holds. No
// polling interval and no budget decides a passing test: the one clock is a failure limit, so
// that a wait that never comes true fails with what it waited for instead of hanging the run.
//
// `drain()`: the barrier before asserting that something did NOT happen. It resolves after one
// full turn of the event loop, by which time every promise chain the code under test started
// has run to its end or to a wait on something outside it. It is a barrier only for a path that
// waits on no timer and no I/O of its own (each use says which path it closes).

/** A wait that never comes true fails after this long, naming what it waited for. */
export const FAILURE_LIMIT_MS = 30_000;

export function progress() {
  let waiters = [];
  const bump = () => {
    const woken = waiters;
    waiters = [];
    for (const wake of woken) wake();
  };
  const until = async (check, what) => {
    if (check()) return;
    let timer;
    const limit = new Promise((_resolve, reject) => {
      timer = setTimeout(() => reject(new Error(`never happened (${FAILURE_LIMIT_MS} ms): ${what}`)), FAILURE_LIMIT_MS);
    });
    try {
      while (!check()) await Promise.race([new Promise((resolve) => waiters.push(resolve)), limit]);
    } finally {
      clearTimeout(timer);
    }
  };
  return { bump, until };
}

/** One full event-loop turn: every pending promise chain has run (see above). */
export const drain = () => new Promise((resolve) => setImmediate(resolve));

/** A promise with its resolve outside: the fake resolves it when the event happens. */
export function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}
