//! Open-file headroom: raise this process's soft `RLIMIT_NOFILE` toward its
//! hard limit at start, before the engine or the UI open anything.
//!
//! A macOS app launched from Finder or the Dock inherits launchd's default
//! soft limit of 256 files. The engine holds a socket per joined chat room,
//! plus its databases, logs, pipes and the GPU driver's files; 0.4.11 ran
//! out at boot (`Too many open files`, os error 24) and took the UI down with
//! it inside Metal's library loading. The hard limit is usually unlimited, so
//! the soft one can simply be raised: on macOS to at most `OPEN_MAX` (10240 —
//! `setrlimit` refuses more, `RLIM_INFINITY` included), elsewhere to at most
//! 65536. Children (Pi, terminals, tools) inherit the raised limit.

/// macOS's per-process ceiling (`OPEN_MAX` in `<sys/syslimits.h>`).
#[cfg(target_os = "macos")]
const PLATFORM_CEILING: u64 = 10_240;
/// Enough for any engine; far below what Linux kernels allow by default.
#[cfg(not(target_os = "macos"))]
const PLATFORM_CEILING: u64 = 65_536;

/// The soft limit to ask for, or `None` when the current one is already as
/// high as this would go (never lowers it).
fn wanted_soft_limit(soft: u64, hard: u64, ceiling: u64) -> Option<u64> {
    let target = hard.min(ceiling);
    (target > soft).then_some(target)
}

/// Raise the soft limit; `Ok(Some((old, new)))` when it was raised,
/// `Ok(None)` when it already had the headroom.
pub fn raise_open_files_limit() -> std::io::Result<Option<(u64, u64)>> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes into the valid, owned `rlimit` above.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let (soft, hard): (u64, u64) = (limit.rlim_cur, limit.rlim_max);
    let Some(wanted) = wanted_soft_limit(soft, hard, PLATFORM_CEILING) else {
        return Ok(None);
    };
    limit.rlim_cur = wanted;
    // SAFETY: `setrlimit` only reads the valid `rlimit` above.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Some((soft, wanted)))
}

/// [`raise_open_files_limit`] with its outcome logged; never fails the start.
pub fn raise_and_log() {
    match raise_open_files_limit() {
        Ok(Some((old, new))) => tracing::info!(old, new, "open-file limit raised"),
        Ok(None) => {}
        Err(err) => tracing::warn!(error = %err, "open-file limit could not be raised"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raises_toward_the_hard_limit_but_never_past_the_ceiling() {
        // Finder's 256 with an unlimited hard limit: the ceiling.
        assert_eq!(wanted_soft_limit(256, u64::MAX, 10_240), Some(10_240));
        // A finite hard limit below the ceiling is the target.
        assert_eq!(wanted_soft_limit(256, 4_096, 10_240), Some(4_096));
        // Already there, or above (a shell's `ulimit -n 20000`): untouched.
        assert_eq!(wanted_soft_limit(10_240, u64::MAX, 10_240), None);
        assert_eq!(wanted_soft_limit(20_000, u64::MAX, 10_240), None);
        // Hard equal to soft: nothing to gain.
        assert_eq!(wanted_soft_limit(256, 256, 10_240), None);
    }

    /// In this process, from a low soft limit (as a Finder launch has):
    /// raised, and to no more than the platform allows.
    #[test]
    fn raises_this_processes_soft_limit() {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: valid, owned out-pointer / in-pointer.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
            0
        );
        let hard: u64 = limit.rlim_max;
        limit.rlim_cur = 256.min(limit.rlim_max);
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);

        let raised = raise_open_files_limit().unwrap();
        let expected = hard.min(PLATFORM_CEILING);
        if expected > 256 {
            assert_eq!(raised, Some((256, expected)));
        } else {
            assert_eq!(raised, None);
        }
        // SAFETY: as above.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
            0
        );
        assert_eq!(limit.rlim_cur, expected.max(256.min(hard)));
        // A second call finds the headroom already there.
        assert_eq!(raise_open_files_limit().unwrap(), None);
    }
}
