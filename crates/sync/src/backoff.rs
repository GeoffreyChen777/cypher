//! Reconnect backoff storm guards shared by the registry and chat2 actors
//! (G1b, docs/design/do-cost.md): ±20% decorrelation jitter and per-actor
//! rate-limiting of sibling-dial (`Waited::Online`) wakes.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Minimum spacing between honored sibling-dial (`Waited::Online`) reconnect
/// wakes per actor: a flapping sibling must not tight-loop this actor's dials.
pub(crate) const ONLINE_WAKE_MIN_INTERVAL: Duration = Duration::from_secs(10);

/// Apply ±20% decorrelation jitter to `base`, keeping every delay in
/// `[base * 0.8, base * 1.2]`. Mixes wall-clock nanoseconds with a monotonic
/// counter so actors waking in the same millisecond still spread out.
pub(crate) fn jitter_backoff(base: Duration) -> Duration {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos()))
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let seed = mix64(nanos ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    jitter_backoff_with(base, seed)
}

/// Deterministic ±20% jitter from `seed`: maps uniformly across `[800, 1200]`
/// thousandths of `base`.
pub(crate) fn jitter_backoff_with(base: Duration, seed: u64) -> Duration {
    let millis = base.as_millis() as u64;
    if millis == 0 {
        return base;
    }
    let permille = 800 + (seed % 401);
    Duration::from_millis(millis.saturating_mul(permille) / 1000)
}

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_stays_within_plus_or_minus_twenty_percent() {
        for base_ms in [250u64, 500, 1_000, 5_000, 30_000] {
            let base = Duration::from_millis(base_ms);
            let lo = Duration::from_millis(base_ms * 80 / 100);
            let hi = Duration::from_millis(base_ms * 120 / 100);
            let mut saw_below = false;
            let mut saw_above = false;
            for seed in 0..401u64 {
                let jittered = jitter_backoff_with(base, seed);
                assert!(
                    (lo..=hi).contains(&jittered),
                    "base={base:?} seed={seed} got={jittered:?} expected=[{lo:?}, {hi:?}]"
                );
                if jittered < base {
                    saw_below = true;
                }
                if jittered > base {
                    saw_above = true;
                }
            }
            assert!(
                saw_below && saw_above,
                "base={base:?} should span both sides"
            );
        }
        assert_eq!(jitter_backoff_with(Duration::ZERO, 123), Duration::ZERO);
    }

    #[test]
    fn live_jitter_stays_within_bounds_and_decorrelates() {
        let base = Duration::from_secs(10);
        let lo = Duration::from_secs(8);
        let hi = Duration::from_secs(12);
        let samples: Vec<Duration> = (0..64).map(|_| jitter_backoff(base)).collect();
        for sample in &samples {
            assert!((lo..=hi).contains(sample), "sample={sample:?}");
        }
        let first = samples[0];
        assert!(
            samples.iter().any(|s| *s != first),
            "consecutive calls should decorrelate"
        );
    }
}
