// The hook bridge's stall watchdog (owner decision 2026-12-12, agy round 5 item 4): agy's hook may
// wait up to 24 h for the OWNER (plugin 1.0.2's hook timeout, N2), but a bridge that hears nothing
// back while no owner card is pending is hung (a stuck driver, a lost reply), and agy's call would
// hang with it for a day. So the bridge fails the call (deny) once `stallMs` have passed with no
// answer, counting only the time during which no owner card was pending: the driver tells every
// waiting hook when an owner card opens and when none is left (`{"type":"owner","pending":…}`),
// and the clock stops while one is open. A driver that never says so (hung before it could) is
// timed from the request on.
//
// Pure and clock-injected so the rule is tested without waiting (hook-watchdog.test.mjs).

/** The default stall budget: 2 minutes without an answer and without a pending owner card. */
export const HOOK_STALL_MS = 120_000;

/**
 * Starts timing at once. `owner(true|false)` pauses/resumes the clock; `stop()` ends it (an answer
 * came). `onStall` runs at most once, when the unpaused time reaches `stallMs`.
 */
export function hookWatchdog({ stallMs = HOOK_STALL_MS, onStall, now = Date.now, setTimer = setTimeout, clearTimer = clearTimeout }) {
  let used = 0;
  let since = now();
  let paused = false;
  let done = false;
  let timer;
  const arm = () => {
    timer = setTimer(() => {
      if (done) return;
      done = true;
      onStall();
    }, Math.max(0, stallMs - used));
  };
  arm();
  return {
    owner(pending) {
      if (done || Boolean(pending) === paused) return;
      paused = Boolean(pending);
      if (paused) {
        clearTimer(timer);
        used += now() - since;
      } else {
        since = now();
        arm();
      }
    },
    stop() {
      done = true;
      clearTimer(timer);
    },
    /** Unpaused time so far (tests). */
    elapsed: () => used + (paused || done ? 0 : now() - since),
  };
}
