// The hook bridge's stall watchdog (hook-watchdog.mjs) on a fake clock: 2 minutes of no answer
// while no owner card is pending fail the call; time with an owner card pending does not count.
import assert from "node:assert/strict";
import { test } from "node:test";
import { HOOK_STALL_MS, hookWatchdog } from "./hook-watchdog.mjs";

function fakeClock() {
  let t = 0;
  const timers = new Map();
  let seq = 0;
  return {
    now: () => t,
    setTimer: (fn, ms) => {
      const id = ++seq;
      timers.set(id, { fn, at: t + ms });
      return id;
    },
    clearTimer: (id) => timers.delete(id),
    advance(ms) {
      const end = t + ms;
      for (;;) {
        const due = [...timers.entries()].filter(([, timer]) => timer.at <= end).sort((a, b) => a[1].at - b[1].at)[0];
        if (!due) break;
        timers.delete(due[0]);
        t = due[1].at;
        due[1].fn();
      }
      t = end;
    },
  };
}

test("the default stall budget is 2 minutes", () => {
  assert.equal(HOOK_STALL_MS, 120_000);
});

test("no answer and no owner card: the call fails at 2 minutes, not before", () => {
  const clock = fakeClock();
  let stalled = 0;
  hookWatchdog({ ...clock, onStall: () => stalled++ });
  clock.advance(119_999);
  assert.equal(stalled, 0);
  clock.advance(1);
  assert.equal(stalled, 1);
  clock.advance(600_000);
  assert.equal(stalled, 1, "at most once");
});

test("time with an owner card pending does not count: a day of waiting on the owner never stalls", () => {
  const clock = fakeClock();
  let stalled = 0;
  const dog = hookWatchdog({ ...clock, onStall: () => stalled++ });
  clock.advance(60_000);
  dog.owner(true);
  clock.advance(24 * 3600_000);
  assert.equal(stalled, 0);
  assert.equal(dog.elapsed(), 60_000);
  // The owner answered; the driver then hangs: the remaining minute runs out.
  dog.owner(false);
  clock.advance(59_999);
  assert.equal(stalled, 0);
  clock.advance(1);
  assert.equal(stalled, 1);
});

test("repeated owner states are idempotent; an answer stops the clock", () => {
  const clock = fakeClock();
  let stalled = 0;
  const dog = hookWatchdog({ ...clock, onStall: () => stalled++ });
  dog.owner(false);
  dog.owner(false);
  clock.advance(30_000);
  dog.owner(true);
  dog.owner(true);
  clock.advance(30_000);
  dog.owner(false);
  clock.advance(30_000);
  assert.equal(dog.elapsed(), 60_000);
  dog.stop();
  clock.advance(10 * 60_000);
  assert.equal(stalled, 0);
});
