# Linux: the engine `it` binary's intermittent SIGSEGV

Branch `cypher/linux-it-sigsegv`, from main `1d53fa62` (0.4.14). Commit only.

## Summary

- **What killed the process.** A tokio worker running the diff RPC (`GetCheckoutFileDiffText` →
  `capture_diff_against` → `Repos::git`) had **2,640 bytes** of its 2 MiB stack left while it read the
  pipes of a `git` child. When that child exited, its SIGCHLD was delivered to this very thread, and the
  handler (tokio's, installed with `SA_RESTART | SA_SIGINFO`, no `SA_ONSTACK`) needs its signal frame on
  the thread's own stack: about 3.2 KB on CPUs with AVX-512, about 4.7 KB on arm64. The frame did not fit,
  so the kernel raised SIGSEGV itself (`si_code = SI_KERNEL`). On arm64 the same path also overflows the
  stack outright.
- **Why the stack was full.** `capture_git` (`crates/engine/src/git/diff_sync.rs`) held a
  `[0u8; 64 * 1024]` buffer across `.await`, so its future was ~67 KB. Workspace crates build at
  `opt-level = 0` in the dev profile, and there every await or `Box::pin` of a future gets a stack slot of
  its full size (no stack-slot sharing). That 64 KiB was paid again in every caller. The four largest
  poll frames on the path were `get_checkout_file_diff_text` 954 KB, `capture_diff_against` 675 KB, the
  RPC dispatcher 305 KB (185 KB after the fix) and `capture_diff` 135 KB. Together that is 2.07 MB of a
  2,097,152-byte stack.
- **Fix.** The buffer moves to the heap (`vec![0u8; 64 * 1024]`). After the fix, the deepest worker read
  across all 33 `repos::` tests leaves 1,807,224 bytes free (x64) and 1,803,600 (arm64). The old test
  `checkout_file_diff_text_rpc_fits_the_default_worker_stack` guarded this path with no margin: it passed
  with 2.7 KB to spare. It is replaced by `checkout_diff_rpcs_fit_in_half_a_worker_stack`, which runs the
  working, branch and commit diff RPCs on 1 MiB workers. With main's `capture_git` it fails on every run
  ("thread 'half-stack-worker' has overflowed its stack", 3 of 3 on x64 and 3 of 3 on arm64).
- **Before / after** (GitHub's runners, whole `it` suite, the already-built binary looped):
  - x64 under gdb: **8 SIGSEGV in 60 rounds** before, plus 4 in 12 in the kernel-trace runs. After:
    **0 in 128**, of which 92 were on AVX-512 CPUs, the only ones where main crashed.
  - arm64: **120 crashes in 120 rounds** before, **0 in 77** after.
  - x64 without gdb: 0 in 78 rounds before and 0 in 117 after. Today's runners rarely hit it without a
    debugger (see "Why only sometimes"), so these rounds show no regression but prove nothing on their
    own.

## The crash, as the kernel reports it

Every x64 crash caught under gdb (8 of 8 in run [49367101225]) stops in the same place, and
`$_siginfo` names a signal the kernel raised itself, not a memory access and not a `kill`:

```
Thread 1080 "tokio-rt-worker" received signal SIGSEGV, Segmentation fault.
PROBE: siginfo: si_signo=11 si_errno=0 si_code=128          <- SI_KERNEL
PROBE: siginfo: _sigfault.si_addr=0x0
PROBE: siginfo: _kill.si_pid=0 _kill.si_uid=0
PROBE: sp=0x7ffff63f5a50 in mapping [7ffff63f5000-7ffff65f5000 rw-p 00000000 00:00 0]
PROBE: mapping below it: [7ffff63f4000-7ffff63f5000 ---p 00000000 00:00 0]     <- guard page
PROBE: headroom: 2640 bytes between sp and the mapping's bottom (mapping 2097152 bytes, 2094512 used above sp)
PROBE: status: SigCgt:	0000000100010440
PROBE: open fds=1107 threads=45
PROBE: limits: Max open files            65536                65536                files
#0  0x00007ffff7d1b9aa in __GI___libc_read (nbytes=59, buf=0x7fffe81eed95, fd=1002)
=> 0x7ffff7d1b9aa <__GI___libc_read+74>:	cmp    $0xfffffffffffff000,%rax
```

`SigCgt` `0x100010440` means handlers are installed for SIGBUS (7), SIGSEGV (11), **SIGCHLD (17)** and
glibc's internal signal 33; SIGPIPE is ignored (`SigIgn` `0x1000`). All 8 crashes show the same
2,640 bytes. They came on three AVX-512 CPUs: Xeon 6975P-C (2), EPYC 9V74 (5) and EPYC 9V45 (1).

The kernel's own signal trace pins down which delivery failed. Run [49374215720] is unmodified main
with the `signal_generate` / `signal_deliver` tracepoints on. Arm64, a plain run with no debugger:

```
git-14139              signal_generate: sig=17 errno=0 code=1 comm=tokio-rt-worker pid=14120 grp=1 res=0
tokio-rt-worker-14120  signal_deliver:  sig=17 errno=0 code=1 sa_handler=aba583e6d0ec sa_flags=10000004
tokio-rt-worker-14120  signal_generate: sig=11 errno=0 code=128 comm=tokio-rt-worker pid=14120 grp=0 res=0
tokio-rt-worker-14120  signal_deliver:  sig=11 errno=0 code=128 sa_handler=aba583eaa5d0 sa_flags=8000004
tokio-rt-worker-14120  signal_generate: sig=11 errno=0 code=2 comm=tokio-rt-worker pid=14120 grp=0 res=0
tokio-rt-worker-14120  signal_deliver:  sig=11 errno=0 code=2 sa_handler=0 sa_flags=0
```

Reading it line by line:

1. `git` exits, and its SIGCHLD goes to thread 14120.
2. The SIGCHLD is delivered to its handler. `sa_flags` `0x10000004` is `SA_RESTART | SA_SIGINFO`, with no
   `SA_ONSTACK` (`0x08000000`).
3. 11 µs later the kernel raises SIGSEGV with `code=128` on the same thread.
4. Rust std's stack-overflow handler (`SA_ONSTACK | SA_SIGINFO`) runs on its alternate stack. The
   address is 0, not in the guard page, so it resets itself to the default action and returns.
5. 0.34 ms later the thread faults for real (`code=2`, SEGV_ACCERR), and the default action kills the
   process. That is the plain `signal: 11, SIGSEGV` that CI shows.

x64 behaves the same, on a Xeon 6975P-C and a Xeon Platinum 8573C (under gdb; the `code=4` SIGCHLDs to gdb
are ptrace's own):

```
git-38974              signal_generate: sig=17 errno=0 code=1 comm=tokio-rt-worker pid=38924 grp=1 res=0
tokio-rt-worker-38924  signal_deliver:  sig=17 errno=0 code=1 sa_handler=555559a9f860 sa_flags=14000004
tokio-rt-worker-38924  signal_generate: sig=11 errno=0 code=128 comm=tokio-rt-worker pid=38924 grp=0 res=0
```

All six traced crashes (2 arm64, 2 on each Xeon) show this sequence: a SIGCHLD delivered with a handler,
then within 3–11 µs a kernel-raised SIGSEGV on the same thread.

## Why the stack was full

The probe walked the faulting thread's frames and took the difference between consecutive stack
pointers. Unmodified main, run [49368887517], at the deepest worker `read` of the old
`checkout_file_diff_text_rpc_fits_the_default_worker_stack` (2,680 bytes left on x64, 2,784 on arm64).
The same sizes show up in every crash backtrace:

| Frame (poll function) | x64 bytes | arm64 bytes |
|---|---:|---:|
| `cypher_engine::rpc::diffs::get_checkout_file_diff_text::{closure#0}` | 954,160 | 954,304 |
| `cypher_engine::git::diff_sync::capture_diff_against::{closure#0}` | 674,720 | 674,912 |
| `<EngineRpc as RpcService>::handle::{closure#0}` (the dispatcher) | 305,488 | 306,752 |
| `cypher_engine::git::diff_sync::capture_diff::{closure#0}` | 134,848 | 134,880 |
| `cypher_rpc::server::handle_request::{closure#0}` | 4,800 | 4,864 |
| everything else (tokio, std, `Repos::git`, …), 40-odd frames | < 4,000 each | < 4,400 each |

`capture_diff` only awaits `capture_diff_against`, and its frame is 134,848 = 2 × 67,424 bytes: two
copies of a ~67 KB future. That size comes from `capture_git`'s `let mut buf = [0u8; 64 * 1024];`.
The buffer lives across `.await`, so it is part of the future, and so is every future that awaits it.

Workspace crates build with `opt-level = 0` (`[profile.dev]` in `Cargo.toml`). At that level LLVM gives
every temporary its own stack slot, and futures are built on the stack before they are awaited or boxed.
A poll function's frame is therefore roughly the sum of the futures it creates:

- `capture_diff_against` creates several `capture_git` futures;
- `get_checkout_file_diff_text` creates seven `Box::pin(capture_…)` futures;
- the dispatcher creates one future per RPC arm.

`Box::pin` moves a future to the heap, but at `opt-level = 0` the future is first built in a stack slot of
its full size, so boxing did not take it off the stack. The dispatcher's existing comment says boxing was
added because the diff handlers had overflowed a worker stack before; it is updated to say this.

After the fix, the same measurement across all 33 `repos::` tests on default 2 MiB workers (run
[49371545819]) finds the deepest worker read leaving **1,807,224 bytes** free on x64 (EPYC 9V74 and 7763)
and **1,803,600** on arm64. That deepest read is now on `SearchFiles`, not the diff RPC. The dispatcher
frame there is 184,736 bytes; the git frames are 3–13 KB.

## Why only sometimes, and why mostly not on x64 without a debugger

- **The SIGCHLD handler exists only in the whole suite.** tokio 1.53 reaps children through a pidfd on
  Linux and installs no SIGCHLD handler. The exception is a `Child` dropped while it still runs: that one
  goes to tokio's orphan queue, which installs the SIGCHLD handler on first use (`process/unix/orphan.rs`,
  via signal-hook-registry 1.4.8: `SA_RESTART | SA_SIGINFO`, no `SA_ONSTACK`). An strace of the single diff
  test shows no SIGCHLD handler. Every whole-suite crash shows one in `SigCgt`, so some earlier test left
  an orphan. Without a handler, SIGCHLD is ignored and needs no frame.
- **SIGCHLD lands on the deepest thread.** The kernel sends SIGCHLD to the child's parent task, which for a
  thread that spawned the child is that thread itself (`do_notify_parent` → `complete_signal`). That is
  exactly the worker reading the child's stdout and stderr at the bottom of the diff path. The trace's
  `pid=` on every SIGCHLD is the thread that then faults.
- **It needs a big signal frame.** On x86-64 the frame is a 128-byte red zone, plus the XSAVE image, plus
  a 440-byte `rt_sigframe`.
  - With AVX-512 the XSAVE image is 2,560 bytes. The boot log's offsets show user state up to the AMX tile
    config; tile data is left out until a process asks for it. That makes about 3.2 KB, more than 2,640.
  - On an AVX2-only CPU such as the EPYC 7763 it is about 1.5 KB, which fits. The data agrees: under gdb
    on unmodified main, the 7763 had 0 crashes in 25 rounds, while the AVX-512 CPUs had 12 in 72. That
    count includes the trace jobs, which stopped after their second crash.
  - These frame sizes are computed from the kernel's layout, not measured. `AT_MINSIGSTKSZ` on the Xeon is
    11,952, but that counts AMX tile data.
  - On arm64, `AT_MINSIGSTKSZ` is 4,720. Its 2,736 and 3,792 bytes of headroom never fit a frame, and
    28 of its 40 gdb stops were plain overflows: `si_code=2` with `sp` 80 bytes inside glibc's 64 KiB
    guard, in `tokio::process::Child::wait`.
- **The timing window is narrow on x64.** The signal must arrive while the thread is in the read itself.
  Under gdb every SIGCHLD stops the thread, which widens the window: 8 crashes in 60 rounds under gdb, 0 in
  78 without it on the same kinds of CPU today. CI's own failures on 2026-12-14 were without gdb, on the Azure
  runners of that morning.

### Ruled out

- **A small alternate signal stack.** strace (`rt_sigaction`, `sigaltstack`, one test) shows Rust std
  giving each of its threads an alternate stack: `ss_size=11952` on x64, which is `AT_MINSIGSTKSZ`, and
  16,384 on arm64. No other size appears. Only std's own SIGSEGV/SIGBUS handlers use them (`SA_ONSTACK`),
  and the frame that failed was SIGCHLD's, on the worker's normal stack (the trace's `sa_flags`).
- **fd or thread exhaustion, or `select()` with fd ≥ 1024.** The process had about 1,100 fds open
  (limit 65,536) and 43–45 threads at the crash. The repository has no `select`, `FD_SET` or `fd_set`. An
  overflow of an `fd_set` on the stack would fault at an address (SEGV_MAPERR or SEGV_ACCERR) or abort in
  `__stack_chk_fail`; it would not produce `SI_KERNEL`. The fd numbers around 1080 presumably come from
  the many engines that run side by side in one test process (not counted per engine).
- **A SIGSEGV sent by another process.** `si_pid=0` and `SI_KERNEL`, and the trace shows the kernel
  raising it from the thread's own context.

## The fix

- `crates/engine/src/git/diff_sync.rs`: `capture_git`'s read buffer is a `Vec` on the heap, so the future
  carries 24 bytes for it instead of 65,536. Behaviour is unchanged: same reads, same cap, same kill when
  truncated.
- `crates/engine/tests/it/repos/repos_diffs_terminals.rs`:
  - The new `checkout_diff_rpcs_fit_in_half_a_worker_stack` builds its own runtime with workers named
    `half-stack-worker` and `thread_stack_size(1 MiB)`.
  - It runs `GetCheckoutDiff` and then `GetCheckoutFileDiffText` in `working`, `branch` and `commit` modes,
    checking the texts.
  - If this path ever needs more than half a worker stack again, the binary aborts on every run with a
    message naming the thread, instead of crashing now and then.
  - It replaces `checkout_file_diff_text_rpc_fits_the_default_worker_stack`, which passed on main with
    2.7 KB to spare.
- `crates/engine/src/rpc.rs`: the dispatcher's comment says what boxing does and does not do, and points
  at the new test.
- `docs/development/README.md`: Rust convention 13: a buffer held across `.await` goes on the heap.

Not changed, deliberately:

- **No larger worker stacks.** That would hide the next large future, just as the old test's zero margin
  did.
- **No `SA_ONSTACK` added to tokio's handler.** The thread would still be 2.6 KB from a real overflow.
- **No change to the dev profile's `opt-level`.** That would change every developer's build.
- **No `clippy::large_futures`.** It only flags `.await` of a large future and suggests `Box::pin`, which,
  as shown above, does not take the future off the stack at `opt-level = 0`.

## Before and after

The probe (throwaway branches, below) builds the `it` binary exactly as `scripts/check.sh rust-test` does
and loops the whole suite in the job: plain, and under gdb with a script that prints `$_siginfo`, the
stack mapping, `/proc` status and per-frame sizes at a stop.

**Before, unmodified main `1d53fa62`**:

- [49367101225]: the rounds in the table below.
- [49368887517]: depth and strace only.
- [49374215720]: kernel signal trace, stopping after two crashes.

| Runner | CPU | Mode | Rounds | SIGSEGV | SIGABRT (stack overflow) | Assertion failure | Clean |
|---|---|---|---:|---:|---:|---:|---:|
| x64 | AMD EPYC 9V45 | gdb | 19 | 1 | 0 | 3 | 15 |
| x64 | Intel Xeon 6975P-C | gdb | 20 | 2 | 0 | 0 | 18 |
| x64 | AMD EPYC 9V74 | gdb | 21 | 5 | 0 | 1 | 15 |
| x64 | Intel Xeon 6975P-C | plain | 20 | 0 | 0 | 0 | 20 |
| x64 | AMD EPYC 9V74 | plain | 19 | 0 | 0 | 0 | 19 |
| x64 | Intel Xeon 6975P-C | plain | 20 | 0 | 0 | 0 | 20 |
| x64 | AMD EPYC 7763 | plain | 19 | 0 | 0 | 1 | 18 |
| arm64 | Neoverse-N2 | gdb | 40 | 40 | 0 | 0 | 0 |
| arm64 | Neoverse-N2 | plain | 40 | 24 | 16 | 0 | 0 |
| arm64 | Neoverse-N2 | plain | 40 | 20 | 20 | 0 | 0 |
| x64, trace | Xeon 6975P-C / Xeon Platinum 8573C | gdb | 4 / 8 | 2 / 2 | 0 | 0 | 2 / 6 |
| x64, trace | AMD EPYC 7763 (AVX2 only) | gdb | 25 | 0 | 0 | 0 | 25 |
| arm64, trace | Neoverse-V3 | plain | 2 | 2 | 0 | 0 | 0 |

**After, the fix `cb649eb2`** ([49371545819]; the code is identical to this branch's head, where only
comments and docs changed since):

| Runner | CPU | Mode | Rounds | SIGSEGV | SIGABRT (stack overflow) | Assertion failure | Clean |
|---|---|---|---:|---:|---:|---:|---:|
| x64 | AMD EPYC 9V74 | gdb | 18 | 0 | 0 | 0 | 18 |
| x64 | AMD EPYC 7763 | gdb | 18 | 0 | 0 | 5 | 13 |
| x64 | Intel Xeon 6975P-C | plain | 20 | 0 | 0 | 1 | 19 |
| x64 | Intel Xeon 6975P-C | plain | 20 | 0 | 0 | 3 | 17 |
| x64 | Intel Xeon 6975P-C | plain | 20 | 0 | 0 | 0 | 20 |
| x64 | AMD EPYC 7763 | plain | 19 | 0 | 0 | 3 | 16 |
| x64 | AMD EPYC 7763 | plain | 19 | 0 | 0 | 0 | 19 |
| arm64 | Neoverse-N2 | gdb | 19 | 0 | 0 | 3 | 16 |
| arm64 | Neoverse-N2 | plain | 19 | 0 | 0 | 2 | 17 |
| arm64 | Neoverse-V3 | plain | 20 | 0 | 0 | 2 | 18 |

In total: x64 had 0 crashes in 134 rounds, 36 of them under gdb; arm64 had 0 in 58. Under gdb on AVX-512
CPUs, main crashed 8 times in 60 rounds (13 %). The chance of 0 in 18 at that rate is about 8 %; at the
EPYC 9V74's own 5 in 21 it is under 1 %. The final run below adds more gdb rounds.

Guard check in the same run: the guard jobs put main's `capture_git` back into the fix branch, rebuilt,
and ran `checkout_diff_rpcs_fit_in_half_a_worker_stack` three times on each architecture. All six runs
exited 134 with `thread 'half-stack-worker' has overflowed its stack` (Xeon 6975P-C, Neoverse-V3). The
same test passes with the fix on every runner above.

**After, this branch's commit `23ab64e9`** ([49379267642], the same code with the final comments):

| Runner | CPU | Mode | Rounds | SIGSEGV | SIGABRT (stack overflow) | Assertion failure | Clean |
|---|---|---|---:|---:|---:|---:|---:|
| x64 | Intel Xeon Platinum 8573C | gdb | 19 | 0 | 0 | 1 | 18 |
| x64 | AMD EPYC 7763 | gdb | 18 | 0 | 0 | 5 | 13 |
| x64 | Intel Xeon 6975P-C | gdb | 19 | 0 | 0 | 1 | 18 |
| x64 | Intel Xeon Platinum 8573C | gdb | 19 | 0 | 0 | 0 | 19 |
| x64 | AMD EPYC 9V74 | gdb | 17 | 0 | 0 | 5 | 12 |
| x64 | Intel Xeon Platinum 8573C | plain | 19 | 0 | 0 | 1 | 18 |
| arm64 | Neoverse-N2 | plain | 19 | 0 | 0 | 0 | 19 |

Across both "after" runs, x64 under gdb had 0 crashes in 128 rounds, 92 of them on AVX-512 CPUs. At
main's rate on those CPUs under gdb (8 in 60), the chance of 0 in 92 is about 2 in a million.

The same run ran CI's Linux stages on this commit: `scripts/check.sh fmt lint` (rustfmt, the headless
`--no-default-features` clippy with `-D warnings`, shellcheck, the scripts checks) is green.
`scripts/check.sh rust-test`, CI's `Test (Linux)` stage, first failed before compiling: cargo got HTTP 403
while fetching the `gpui` git dependency. Re-run, it is green: 65 test binaries, 0 failures. The `it`
binary had 453 passed, 0 failed, 5 ignored (Xeon 6975P-C), including
`checkout_diff_rpcs_fit_in_half_a_worker_stack`.

## Verified vs inferred

Verified on GitHub's runners (runs linked above):

- The crash is a kernel-raised SIGSEGV (`SI_KERNEL`, `si_addr=0`, `si_pid=0`). It comes 3–11 µs after a
  SIGCHLD was delivered to the same worker with `SA_RESTART | SA_SIGINFO` and no `SA_ONSTACK`. The
  evidence: 8 x64 and 12 arm64 such stops under gdb, plus 6 crashes traced by the kernel, on 4 x64 CPU
  models and 2 arm64 models.
- The worker had 2,640–3,792 bytes of stack left. The diff RPC's four poll frames total 2.07 MB, and
  `capture_git`'s future is about 67 KB.
- On arm64, main crashes in every whole-suite round, by the signal-frame failure or by a plain overflow.
- After the fix the same path leaves more than 1.8 MB free, and the counts above are clean of SIGSEGV.
- The new test fails deterministically against main's `capture_git` and passes with the fix.
- Rust std's alternate stacks are 11,952 bytes (x64) and 16,384 bytes (arm64), used only by its
  SIGSEGV/SIGBUS handler. There is no `select()` in the repository, and the fd count is about 1,100.

Inferred, not measured:

- The x64 signal-frame size: about 3.2 KB with AVX-512, about 1.5 KB with AVX2 only. It is computed from
  the kernel's layout and the boot log's XSAVE offsets.
- That SIGCHLD reaches the spawning thread because the kernel prefers the child's parent task. This comes
  from kernel source; the trace shows that the target is the thread that then faults.
- That CI's plain-run crashes on 2026-12-14 (Azure runners) had the same cause. Their backtraces match,
  but no `$_siginfo` was taken there.
- Release builds: not examined. With optimisation, LLVM shares stack slots, so the frames would be far
  smaller. The 67 KB future was there too and is gone with the fix.
- macOS (`aarch64-apple-darwin`): not examined. tokio uses its SIGCHLD reaper there always, so the
  handler is present; the dev app's engine workers run the same unoptimised path.

## Other failures seen in these rounds (not this bug, not fixed here)

With the crash gone, arm64 runs the suite to the end for the first time, and some rounds on both
architectures still end in an assertion failure. None is in the diff or git-capture code:

- `turns::lost_runs::a_graceful_stop_while_asking_settles_the_run`
- `turns::command_signatures::the_host_runs_only_commands_device_trust_accepts`
- `turns::command_signatures::runs_launch_from_signed_records_not_the_row`
- `bots::topics::owner_topic_command`
- `bots::topics::the_close_pass_summarizes_and_catches_missed_decisions`
- `bots::network::an_engine_start_pulls_every_room`
- `bots::network::a_push_room_is_pulled_on_nudges_not_every_minute`
- `bots::network::the_owners_photo_reaches_connections_and_follows_changes`
- `bots::work::however_a_plan_ends_its_open_steps_end_with_it`
- `bots::work::plan_level::the_owner_changes_a_running_plans_level_in_every_session_at_once`
- `subagents::child_bridge::child_question_is_forwarded_to_the_parent_and_answered_there`
- `subagents::child_bridge::a_question_forwarded_into_an_ended_parent_stays_asking`
- `subagents::child_bridge::a_parent_between_turns_still_gets_the_question`
- `subagents::child_bridge::parent_delete_cascades_to_children`
- `turns::lost_runs::a_quit_cut_short_is_settled_on_boot_and_its_question_answered`
- `bots::work::approvals_gate_tainted_threads_and_others_sessions`
- `e2e::conversion::a_workspace_converts_as_a_unit_closed_topics_first`

Most happened under gdb or on the slower EPYC 7763; several appear on unmodified main as well. They need
their own root-cause work. CI does not run the Rust suites on arm64, which is why arm64's every-round
crash was never seen there.

## What the brief got wrong or left out

- **"An alternate signal stack too small"** is wrong. The failing frame was on the worker's own stack:
  tokio's SIGCHLD handler has no `SA_ONSTACK`. The only alternate stacks are Rust std's, sized to
  `AT_MINSIGSTKSZ`, and only std's SIGSEGV/SIGBUS handler uses them. Neither the hypothesis's "SIGCHLD
  from the exiting git child" nor "the CPU's saved state" was wrong; the stack was.
- **The fd numbers around 1080 are a red herring.** About 1,100 fds are open in a process allowed
  65,536, and nothing in the repository uses `select()`.
- **"Intermittent" holds only for x64.** On arm64 every whole-suite round of main crashed (120 of 120).
  The x64 rate depends on the runner's CPU: AVX-512 is needed for the frame not to fit. Without a debugger,
  today's x64 runners did not crash once in 78 rounds, so the same probe without gdb cannot show a
  before/after difference on x64. The gdb rounds and arm64 can.
- **The test named for this path was itself the reason it went unnoticed.**
  `checkout_file_diff_text_rpc_fits_the_default_worker_stack` passed as long as the path fit at all, which
  it did with 2.7 KB to spare.
- **"Fix at the root (product or test-support code)".** The root is product code (`capture_git`), and it
  matters beyond tests: the development app's engine runs the same unoptimised RPC path on 2 MiB tokio
  workers.

## Probe branches

Each was pushed to `origin` only to run a push-triggered probe workflow
(`.github/workflows/ci-it-probe.yml` plus `.github/it-probe/*`). Each was built with a separate index and
`git commit-tree` on top of the tested commit, and none of it is on this branch. All of them are deleted:

| Branch | Probe commit (on top of) | Run | What |
|---|---|---|---|
| `cypher/linux-it-probe-before` | `0db190e3` (main `1d53fa62`) | [49367101225] | rounds, depth, strace on main |
| `cypher/linux-it-probe-depth` | `54d7bb4a` (main `1d53fa62`) | [49368887517] | depth and strace only, for early numbers |
| `cypher/linux-it-probe-after` | `175e253a` (fix `cb649eb2`) | [49371545819] | rounds, depth, strace, guard check |
| `cypher/linux-it-probe-ftrace` | `53871fc1` (main `1d53fa62`) | [49374215720] | kernel signal trace at the crash |
| `cypher/linux-it-probe-final` | `62b2ca43` (this branch, `23ab64e9`) | [49379267642] | rounds, CI's fmt/lint and rust-test stages |

`git ls-remote origin 'refs/heads/cypher/linux-it-probe*'` lists none of them. The workflow runs stay
in the Actions history. No pull request was opened, and nothing was pushed to main or to a tag.

[49367101225]: https://github.com/GeoffreyChen777/cypher/actions/runs/49367101225
[49368887517]: https://github.com/GeoffreyChen777/cypher/actions/runs/49368887517
[49371545819]: https://github.com/GeoffreyChen777/cypher/actions/runs/49371545819
[49374215720]: https://github.com/GeoffreyChen777/cypher/actions/runs/49374215720
[49379267642]: https://github.com/GeoffreyChen777/cypher/actions/runs/49379267642
