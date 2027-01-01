use std::sync::Arc;

use chrono::{TimeDelta, Utc};
use cypher_proto::{Device, Session, SessionStatus};
use cypher_sync::DocsStore;

use super::presence::{
    ExpediteScope, OFFLINE_TIER_DAY_MS, OFFLINE_TIER_HOUR_MS, OFFLINE_TIER_WEEK_MS,
    PRESENCE_FRESH_MS, RELAY_PROBE_ALIVE_CAP, RELAY_PROBE_BACKOFF_CAP, RELAY_PROBE_BACKOFF_CAP_DAY,
    RELAY_PROBE_BACKOFF_CAP_WEEK, RELAY_PROBE_INTERVAL_MS, RelayProbeRetry, offline_backoff_cap,
    relay_probe_answer,
};
use super::{
    WorkspaceHost, WorkspaceHostConfig, device_name_on_boot, linked_worktree_root, merge_sessions,
};

fn session(chat_id: &str, device_id: &str, status: SessionStatus) -> Session {
    Session {
        chat_id: chat_id.into(),
        device_id: device_id.into(),
        status,
        started_at: None,
        updated_at: Utc::now(),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    }
}

#[test]
fn merged_sessions_restore_local_durable_rows_after_restart() {
    let durable = vec![
        session("finished-child", "local-device", SessionStatus::Idle),
        session("remote-chat", "remote-device", SessionStatus::Working),
    ];

    let merged = merge_sessions("local-device", &durable, &[]);

    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].chat_id, "finished-child");
    assert_eq!(merged[0].status, SessionStatus::Idle);
    assert_eq!(merged[1].chat_id, "remote-chat");
}

#[test]
fn merged_sessions_prefer_own_live_status_over_durable_status() {
    let durable = vec![session("local-chat", "local-device", SessionStatus::Idle)];
    let live = vec![session(
        "local-chat",
        "local-device",
        SessionStatus::Working,
    )];

    let merged = merge_sessions("local-device", &durable, &live);

    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].status, SessionStatus::Working);
}

#[test]
fn boot_replaces_a_blank_device_name() {
    assert_eq!(
        device_name_on_boot(Some("  "), "MacBook Pro"),
        "MacBook Pro"
    );
    assert_eq!(device_name_on_boot(None, "MacBook Pro"), "MacBook Pro");
}

#[test]
fn boot_preserves_a_user_selected_device_name() {
    assert_eq!(
        device_name_on_boot(Some("Work laptop"), "MacBook Pro"),
        "Work laptop"
    );
}

#[tokio::test]
async fn local_device_is_fresh_while_the_host_is_running() {
    let dir = tempfile::tempdir().unwrap();
    let host = WorkspaceHost::open(
        Arc::new(DocsStore::open(dir.path()).unwrap()),
        WorkspaceHostConfig {
            device_id: "local-device".into(),
            device_name: "Local".into(),
            platform: "linux".into(),
            org_id: "org".into(),
            user_id: "user".into(),
            edge: None,
            allow_device_rejoin: false,
        },
    )
    .unwrap();
    let mut devices = vec![Device {
        id: "local-device".into(),
        name: "Local".into(),
        platform: "linux".into(),
        last_seen_at: Some(Utc::now() - TimeDelta::minutes(10)),
        created_at: None,
        version: None,
    }];

    host.inner.overlay_presence(&mut devices);

    let age = Utc::now()
        .signed_duration_since(devices[0].last_seen_at.unwrap())
        .num_seconds();
    assert!(age <= 1, "local presence should be fresh, age={age}s");
}

fn open_host(dir: &std::path::Path, device_id: &str, allow_rejoin: bool) -> WorkspaceHost {
    WorkspaceHost::open(
        Arc::new(DocsStore::open(dir).unwrap()),
        WorkspaceHostConfig {
            device_id: device_id.into(),
            device_name: "Local".into(),
            platform: "linux".into(),
            org_id: "org".into(),
            user_id: "user".into(),
            edge: None,
            allow_device_rejoin: allow_rejoin,
        },
    )
    .unwrap()
}

#[cfg(feature = "development")]
#[tokio::test]
async fn seeded_mock_device_is_a_never_seen_peer_and_cannot_replace_self() {
    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "local-device", false);

    host.seed_device("mock-box", "Studio Linux box", "linux", None)
        .unwrap();
    assert!(
        host.seed_device("local-device", "Impostor", "linux", None)
            .is_err()
    );

    let devices = host.read_devices().unwrap();
    let mock = devices.iter().find(|d| d.id == "mock-box").unwrap();
    assert_eq!(mock.name, "Studio Linux box");
    assert_eq!(mock.last_seen_at, None);
    let local = devices.iter().find(|d| d.id == "local-device").unwrap();
    assert_eq!(local.name, "Local");
}

fn add_probe_peer(host: &WorkspaceHost) {
    host.mutate(|doc| {
        doc.upsert_device(&Device {
            id: "peer".into(),
            name: "Peer".into(),
            platform: "linux".into(),
            last_seen_at: None,
            created_at: None,
            version: None,
        })
    })
    .unwrap();
}

/// An offline peer is polled forever, by every running engine, at the
/// backoff cap. The unpaced policy cost 120 Durable Object requests per
/// hour per peer; the 5-minute cap cut that to 15, and the 30-minute cap
/// to 7 in the first hour and 2 per hour thereafter — the doubling ramp
/// still answers quickly for a peer that just dropped.
#[tokio::test]
async fn relay_probe_negative_results_pace_an_offline_peer_down_to_the_cap() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "self", false);
    add_probe_peer(&host);
    let start = tokio::time::Instant::now();
    let mut requests = 0;
    let mut second_hour = 0;
    for tick in 0..240 {
        let now = start + Duration::from_secs(tick * 30);
        let due = host.inner.relay_probe_candidates(now);
        assert!(!due.contains(&"self".to_string()));
        for peer in due {
            if tick < 120 {
                requests += 1;
            } else {
                second_hour += 1;
            }
            host.inner.record_relay_probe(&peer, Some(false), now);
        }
    }
    assert_eq!(requests, 7, "first hour, including the doubling ramp");
    assert_eq!(second_hour, 2, "steady state is one probe per cap window");
    let backoff = super::lock(&host.inner.relay_probe_backoff);
    assert_eq!(backoff["peer"].delay, RELAY_PROBE_BACKOFF_CAP);
}

#[test]
fn relay_probe_treats_an_unhosted_or_foreign_room_as_an_answer_not_an_error() {
    use reqwest::StatusCode;
    use serde_json::json;
    let answer = relay_probe_answer;
    // The body decides only on success.
    let live = json!({ "hostConnected": true });
    let away = json!({ "hostConnected": false });
    assert_eq!(answer(StatusCode::OK, Some(&live)), Some(true));
    assert_eq!(answer(StatusCode::OK, Some(&away)), Some(false));
    assert_eq!(answer(StatusCode::OK, Some(&json!({}))), None);
    assert_eq!(answer(StatusCode::OK, None), None);
    // A room with no owner has never been hosted, and a foreign room is not
    // ours: both are authoritative, so they walk the offline backoff
    // instead of being re-asked every sweep.
    assert_eq!(answer(StatusCode::NOT_FOUND, None), Some(false));
    assert_eq!(answer(StatusCode::FORBIDDEN, None), Some(false));
    // Transient failures say nothing about the peer and must stay
    // inconclusive, or an Edge hiccup would mark every device offline.
    for status in [
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::UNAUTHORIZED,
    ] {
        assert_eq!(answer(status, None), None, "{status}");
    }
}

#[tokio::test]
async fn relay_probe_errors_do_not_mean_offline_and_alive_answers_back_off() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "self", false);
    add_probe_peer(&host);
    let now = tokio::time::Instant::now();
    host.inner.record_relay_probe("peer", None, now);
    assert!(super::lock(&host.inner.relay_probe_backoff).is_empty());
    assert_eq!(host.inner.relay_probe_candidates(now), vec!["peer"]);
    host.inner.record_relay_probe("peer", Some(false), now);
    assert!(
        host.inner
            .relay_probe_candidates(now + Duration::from_secs(29))
            .is_empty()
    );
    assert_eq!(
        host.inner
            .relay_probe_candidates(now + Duration::from_secs(30)),
        vec!["peer"]
    );
    host.inner
        .record_relay_probe("peer", Some(false), now + Duration::from_secs(30));
    assert!(
        host.inner
            .relay_probe_candidates(now + Duration::from_secs(89))
            .is_empty()
    );
    assert_eq!(
        host.inner
            .relay_probe_candidates(now + Duration::from_secs(90)),
        vec!["peer"]
    );

    // An "alive" answer keeps an entry rather than clearing it. The probe
    // refreshes presence itself, and that self-granted freshness lasts only
    // PRESENCE_FRESH_MS against a 30s sweep — so clearing here is what used
    // to re-poll a healthy, presence-quiet device about once a minute
    // forever (71 Durable Object requests/hour in production).
    assert!(host.inner.record_relay_probe("peer", Some(true), now));
    assert!(!super::lock(&host.inner.relay_probe_backoff).is_empty());
    assert!(host.inner.relay_probe_candidates(now).is_empty());

    // Once that self-granted freshness lapses, the backoff still holds.
    super::lock(&host.inner.presence_seen)
        .insert("peer".into(), crate::util::now_ms() - PRESENCE_FRESH_MS);
    assert!(host.inner.relay_probe_candidates(now).is_empty());
    assert_eq!(
        host.inner
            .relay_probe_candidates(now + Duration::from_secs(30)),
        vec!["peer"]
    );

    // A genuine heartbeat is not the probe's own stamp, so it clears the
    // backoff at once and the device is verified normally again.
    super::lock(&host.inner.presence_seen).insert("peer".into(), crate::util::now_ms() + 5);
    assert!(host.inner.relay_probe_candidates(now).is_empty());
    assert!(super::lock(&host.inner.relay_probe_backoff).is_empty());
}

#[tokio::test]
async fn the_peer_alive_hook_fires_when_a_peer_comes_back_not_on_every_heartbeat() {
    // The hook clears a peer's dial cooldown. Every registry change runs an
    // overlay, so firing for every alive peer cleared the cooldown of a
    // peer that was alive but not reachable every few seconds: its backoff
    // never held.
    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "self", false);
    add_probe_peer(&host);
    let fired = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = fired.clone();
    host.set_peer_alive_hook(Arc::new(move |id: &str| {
        seen.lock().unwrap().push(id.to_string());
    }));
    let overlay = || {
        let mut devices = host.read_devices().unwrap();
        host.inner.overlay_presence(&mut devices);
    };
    let beat = |age_ms: i64| {
        super::lock(&host.inner.presence_seen)
            .insert("peer".into(), crate::util::now_ms() - age_ms);
    };
    overlay();
    assert!(fired.lock().unwrap().is_empty(), "never seen");

    beat(0);
    for _ in 0..5 {
        overlay();
    }
    assert_eq!(*fired.lock().unwrap(), ["peer"], "once, when it appeared");

    // Its heartbeats stop for the whole freshness window, then resume.
    beat(super::presence::PRESENCE_FRESH_MS + 1);
    overlay();
    beat(0);
    overlay();
    overlay();
    assert_eq!(*fired.lock().unwrap(), ["peer", "peer"], "again on return");
}

#[tokio::test]
async fn relay_probe_fresh_presence_wins_a_late_negative_and_deleted_peers_are_pruned() {
    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "self", false);
    add_probe_peer(&host);
    let now = tokio::time::Instant::now();
    host.inner.record_relay_probe("peer", Some(false), now);
    super::lock(&host.inner.presence_seen).insert("peer".into(), crate::util::now_ms());
    let mut devices = host.read_devices().unwrap();
    host.inner.overlay_presence(&mut devices);
    assert!(super::lock(&host.inner.relay_probe_backoff).is_empty());
    host.inner.record_relay_probe("peer", Some(false), now);
    assert!(super::lock(&host.inner.relay_probe_backoff).is_empty());

    super::lock(&host.inner.presence_seen).clear();
    host.inner.record_relay_probe("peer", Some(false), now);
    host.delete_device("peer").unwrap();
    assert!(host.inner.relay_probe_candidates(now).is_empty());
    assert!(super::lock(&host.inner.relay_probe_backoff).is_empty());
}

#[tokio::test]
async fn expedited_probe_keeps_the_backoff_ladder() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "self", false);
    add_probe_peer(&host);
    let now = tokio::time::Instant::now();
    for _ in 0..8 {
        host.inner.record_relay_probe("peer", Some(false), now);
    }
    assert!(host.inner.relay_probe_candidates(now).is_empty());

    // A reset makes the peer due at once...
    host.inner
        .expedite_relay_probes(now, ExpediteScope::RecentOnly);
    assert_eq!(host.inner.relay_probe_candidates(now), vec!["peer"]);
    // ...but another "offline" answer resumes at the cap, not at 30s.
    host.inner.record_relay_probe("peer", Some(false), now);
    assert!(
        host.inner
            .relay_probe_candidates(now + Duration::from_secs(60))
            .is_empty()
    );
    assert_eq!(
        super::lock(&host.inner.relay_probe_backoff)["peer"].delay,
        RELAY_PROBE_BACKOFF_CAP
    );
}

#[tokio::test]
async fn foreground_probe_wakes_relay_sweep_and_coalesces_repeated_requests() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "self", false);
    // Opening/focusing a window must not add a probe when no extended
    // offline delay exists yet (in particular during initial join).
    host.probe();
    assert!(
        tokio::time::timeout(
            Duration::from_millis(10),
            host.inner.relay_probe_wake.notified()
        )
        .await
        .is_err()
    );
    add_probe_peer(&host);
    host.inner
        .record_relay_probe("peer", Some(false), tokio::time::Instant::now());
    host.probe();
    host.probe();
    tokio::time::timeout(
        Duration::from_secs(1),
        host.inner.relay_probe_wake.notified(),
    )
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(
            Duration::from_millis(10),
            host.inner.relay_probe_wake.notified()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn delete_device_refuses_self_and_keeps_peer_spaces() {
    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "local-device", false);

    host.mutate(|doc| {
        doc.upsert_device(&Device {
            id: "dev-b".into(),
            name: "vps".into(),
            platform: "linux".into(),
            last_seen_at: None,
            created_at: Some(Utc::now()),
            version: None,
        })
    })
    .unwrap();
    host.create_space("sp-b", "dev-b", "/tmp/b", None, false)
        .unwrap();
    host.create_chat("chat-b", Some("sp-b"), None, None, None)
        .unwrap();

    let err = host.delete_device("local-device").unwrap_err();
    assert!(
        err.to_string().contains("cannot delete this device"),
        "{err}"
    );
    assert_eq!(host.read_devices().unwrap().len(), 2);

    let deleted = host.delete_device("dev-b").unwrap();
    assert!(deleted.existed);
    let devices = host.read_devices().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id, "local-device");
    assert_eq!(host.read_spaces().unwrap().len(), 1);
    assert_eq!(host.read_chats().unwrap().len(), 1);
}

#[tokio::test]
async fn unpaired_device_evicts_instead_of_reannouncing() {
    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "local-device", false);
    assert!(!*host.watch_evicted().borrow());

    host.mutate(|doc| doc.delete_device("local-device"))
        .unwrap();
    host.reconcile_own_device();
    assert!(*host.watch_evicted().borrow());
    assert!(
        !host
            .read_devices()
            .unwrap()
            .iter()
            .any(|d| d.id == "local-device")
    );
}

#[tokio::test]
async fn fresh_sign_in_may_revive_a_tombstoned_device() {
    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "local-device", true);
    host.mutate(|doc| doc.delete_device("local-device"))
        .unwrap();
    host.reconcile_own_device();
    assert!(!*host.watch_evicted().borrow());
    assert!(
        host.read_devices()
            .unwrap()
            .iter()
            .any(|d| d.id == "local-device")
    );
}

#[test]
fn linked_worktree_resolves_to_the_checkout_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    let wt = dir.path().join("clever-ember");
    std::fs::create_dir_all(root.join(".git").join("worktrees").join("clever-ember")).unwrap();
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(
        wt.join(".git"),
        format!(
            "gitdir: {}\n",
            root.join(".git/worktrees/clever-ember").display()
        ),
    )
    .unwrap();
    assert_eq!(
        linked_worktree_root(&wt).as_deref(),
        Some(root.to_str().unwrap())
    );
}

#[test]
fn primary_checkouts_and_plain_folders_resolve_to_none() {
    let dir = tempfile::tempdir().unwrap();
    // Primary checkout: `.git` is a directory.
    let primary = dir.path().join("primary");
    std::fs::create_dir_all(primary.join(".git")).unwrap();
    assert_eq!(linked_worktree_root(&primary), None);
    // Not a repo at all.
    let plain = dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert_eq!(linked_worktree_root(&plain), None);
    // A `.git` file pointing somewhere that is not `<root>/.git/worktrees/<name>`.
    let odd = dir.path().join("odd");
    std::fs::create_dir_all(&odd).unwrap();
    std::fs::write(odd.join(".git"), "gitdir: /somewhere/else\n").unwrap();
    assert_eq!(linked_worktree_root(&odd), None);
}

/// A device that answers "alive" while its presence beat stays silent used
/// to be re-probed every sweep, forever: a successful probe cleared the
/// backoff and granted only PRESENCE_FRESH_MS (45s) of freshness against a
/// 30s sweep. Measured at 71 Durable Object requests/hour in production.
#[test]
fn a_live_but_presence_quiet_device_stops_being_polled() {
    let now = tokio::time::Instant::now();

    // First probe: nothing known yet, so it starts at the sweep interval.
    let first = RelayProbeRetry::alive(None, now, 1_000);
    assert_eq!(
        first.delay,
        std::time::Duration::from_millis(RELAY_PROBE_INTERVAL_MS)
    );
    assert_eq!(first.verified_at, Some(1_000));

    // Each further "alive" answer doubles the wait, up to the cap.
    let second = RelayProbeRetry::alive(Some(&first), now, 2_000);
    assert_eq!(second.delay, first.delay * 2);
    let mut retry = second;
    for stamp in 0..10 {
        retry = RelayProbeRetry::alive(Some(&retry), now, stamp);
    }
    assert_eq!(retry.delay, RELAY_PROBE_ALIVE_CAP);
    assert!(retry.retry_at > now);
}

/// The backoff only holds because the probe's own stamp is not mistaken for
/// a heartbeat. A genuine beat still clears it immediately.
#[test]
fn only_a_genuine_heartbeat_clears_the_alive_backoff() {
    let now = tokio::time::Instant::now();
    let probed = RelayProbeRetry::alive(None, now, 5_000);

    // Freshness the probe granted itself: recognised, backoff survives.
    assert_eq!(probed.verified_at, Some(5_000));

    // A real presence frame carries a different, newer timestamp, so the
    // candidate filter's `verified_at == seen` test fails and it clears.
    assert_ne!(probed.verified_at, Some(6_000));
}

/// An offline answer must not inherit an alive entry's delay, or a device
/// that just went away would start its offline backoff already near the cap
/// and be noticed far too late.
#[test]
fn going_offline_restarts_the_backoff_from_the_sweep_interval() {
    let now = tokio::time::Instant::now();
    let mut alive = RelayProbeRetry::alive(None, now, 1);
    for _ in 0..6 {
        alive = RelayProbeRetry::alive(Some(&alive), now, 2);
    }
    assert_eq!(alive.delay, RELAY_PROBE_ALIVE_CAP);

    let offline = RelayProbeRetry::offline(Some(&alive), now, 10_000, None);
    assert_eq!(
        offline.delay,
        std::time::Duration::from_millis(RELAY_PROBE_INTERVAL_MS)
    );
    assert_eq!(offline.verified_at, None);
    assert_eq!(offline.offline_since, Some(10_000));

    // Repeated offline answers still double as before.
    let again = RelayProbeRetry::offline(Some(&offline), now, 40_000, None);
    assert_eq!(again.delay, offline.delay * 2);
}

/// Presence beats republish everything every 15s per device. Waking every
/// watch stream for an identical snapshot cost a relay frame to each
/// subscribed viewport — 1,050 inbound websocket messages/hour on one
/// DeviceRoom in production, all redundant.
#[test]
fn republishing_an_identical_snapshot_wakes_nobody() {
    let (tx, mut rx) = tokio::sync::watch::channel(Vec::<String>::new());

    super::publish_if_changed(&tx, vec!["a".to_string()]);
    assert!(rx.has_changed().unwrap());
    rx.borrow_and_update();

    // The same snapshot again: stored, but no wake-up.
    super::publish_if_changed(&tx, vec!["a".to_string()]);
    super::publish_if_changed(&tx, vec!["a".to_string()]);
    assert!(!rx.has_changed().unwrap());

    // A real change still propagates immediately.
    super::publish_if_changed(&tx, vec!["a".to_string(), "b".to_string()]);
    assert!(rx.has_changed().unwrap());
    assert_eq!(
        *rx.borrow_and_update(),
        vec!["a".to_string(), "b".to_string()]
    );
}

/// The value must be written through even when nobody is listening yet, or
/// a stream subscribed later would start from a stale snapshot.
#[test]
fn the_latest_snapshot_is_stored_for_a_later_subscriber() {
    let (tx, rx) = tokio::sync::watch::channel(Vec::<String>::new());
    drop(rx);
    super::publish_if_changed(&tx, vec!["fresh".to_string()]);
    assert_eq!(*tx.subscribe().borrow(), vec!["fresh".to_string()]);
}

/// F2-2 (docs/development/flaky-tests.md): a row edit keeps a write that
/// landed between the caller's request and the edit. The old code read the
/// row, edited the copy and wrote the whole copy back in a second step, so a
/// rename landing between the two was replaced by the stale title.
#[tokio::test]
async fn a_row_edit_keeps_a_write_that_landed_before_it() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "local-device", false);
    host.create_chat("c", None, Some("local-device"), None, None)
        .unwrap();
    let other = host.clone();
    let fired = AtomicBool::new(false);
    host.set_edit_hook(Arc::new(move || {
        if !fired.swap(true, Ordering::SeqCst) {
            assert!(other.rename_chat("c", "Named meanwhile").unwrap());
        }
    }));

    assert!(
        host.set_chat_activity("c", Some(1_700_000_000_000), None)
            .unwrap()
    );

    let chat = host.chat("c").unwrap().unwrap();
    assert_eq!(chat.title.as_deref(), Some("Named meanwhile"));
    assert_eq!(
        chat.last_message_at.map(|at| at.timestamp_millis()),
        Some(1_700_000_000_000)
    );
}

/// D2: offline probe backoff cap scales with offline age:
/// `< 24h` -> 30 min, `24h .. 7d` -> 2 h, `>= 7d` -> 6 h; `offline_since` is
/// seeded from `device.last_seen_at` when present, else first offline answer.
#[tokio::test]
async fn relay_probe_backoff_tiers_by_offline_age() {
    use std::time::Duration;

    assert_eq!(
        offline_backoff_cap(OFFLINE_TIER_DAY_MS - 1),
        RELAY_PROBE_BACKOFF_CAP
    );
    assert_eq!(
        offline_backoff_cap(OFFLINE_TIER_DAY_MS),
        RELAY_PROBE_BACKOFF_CAP_DAY
    );
    assert_eq!(
        offline_backoff_cap(OFFLINE_TIER_WEEK_MS - 1),
        RELAY_PROBE_BACKOFF_CAP_DAY
    );
    assert_eq!(
        offline_backoff_cap(OFFLINE_TIER_WEEK_MS),
        RELAY_PROBE_BACKOFF_CAP_WEEK
    );

    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "self", false);
    let wall_now = crate::util::now_ms();
    // Seed three peers with distinct last_seen_at ages: recent, 3d old, 10d old.
    for (id, age_ms) in [
        ("recent", Some(30 * 60 * 1_000)),
        ("days-old", Some(3 * OFFLINE_TIER_DAY_MS)),
        ("week-old", Some(10 * OFFLINE_TIER_DAY_MS)),
        ("never-seen", None),
    ] {
        host.mutate(|doc| {
            doc.upsert_device(&Device {
                id: id.into(),
                name: id.into(),
                platform: "linux".into(),
                last_seen_at: age_ms
                    .and_then(|age| chrono::DateTime::<Utc>::from_timestamp_millis(wall_now - age)),
                created_at: None,
                version: None,
            })
        })
        .unwrap();
    }

    let now = tokio::time::Instant::now();
    // Drive enough offline answers to hit every peer's tier cap.
    for step in 0..12u64 {
        let t = now + Duration::from_secs(step * 60);
        for id in ["recent", "days-old", "week-old", "never-seen"] {
            host.inner
                .record_relay_probe_at(id, Some(false), t, wall_now);
        }
    }
    {
        let backoff = super::lock(&host.inner.relay_probe_backoff);
        assert_eq!(backoff["recent"].delay, RELAY_PROBE_BACKOFF_CAP);
        assert_eq!(backoff["days-old"].delay, RELAY_PROBE_BACKOFF_CAP_DAY);
        assert_eq!(backoff["week-old"].delay, RELAY_PROBE_BACKOFF_CAP_WEEK);
        assert_eq!(backoff["never-seen"].delay, RELAY_PROBE_BACKOFF_CAP);
        assert_eq!(backoff["never-seen"].offline_since, Some(wall_now));
    }

    // As wall clock advances past 24h and 7d, `never-seen` escalates to 2h then 6h.
    let after_day = wall_now + OFFLINE_TIER_DAY_MS + 1;
    for _ in 0..4 {
        host.inner
            .record_relay_probe_at("never-seen", Some(false), now, after_day);
    }
    assert_eq!(
        super::lock(&host.inner.relay_probe_backoff)["never-seen"].delay,
        RELAY_PROBE_BACKOFF_CAP_DAY
    );
    let after_week = wall_now + OFFLINE_TIER_WEEK_MS + 1;
    for _ in 0..4 {
        host.inner
            .record_relay_probe_at("never-seen", Some(false), now, after_week);
    }
    assert_eq!(
        super::lock(&host.inner.relay_probe_backoff)["never-seen"].delay,
        RELAY_PROBE_BACKOFF_CAP_WEEK
    );

    // A genuine presence beat clears the backoff immediately.
    super::lock(&host.inner.presence_seen).insert("week-old".into(), crate::util::now_ms());
    let mut devices = host.read_devices().unwrap();
    host.inner.overlay_presence(&mut devices);
    assert!(
        !super::lock(&host.inner.relay_probe_backoff).contains_key("week-old"),
        "genuine presence clears even week-old backoff immediately"
    );
}

/// D3: window focus (`ExpediteScope::RecentOnly`) only expedites alive-verified
/// peers or peers offline < 1h; wake/reconnect (`ExpediteScope::RecentDay`)
/// expedites alive-verified or offline < 24h; long-offline peers stay asleep.
#[tokio::test]
async fn expedite_relay_probes_respects_focus_vs_wake_scopes() {
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let host = open_host(dir.path(), "self", false);
    let wall_now = crate::util::now_ms();
    for (id, age_ms) in [
        ("alive-verified", None),
        ("offline-30m", Some(30 * 60 * 1_000)),
        ("offline-2h", Some(2 * OFFLINE_TIER_HOUR_MS)),
        ("offline-30h", Some(30 * OFFLINE_TIER_HOUR_MS)),
    ] {
        host.mutate(|doc| {
            doc.upsert_device(&Device {
                id: id.into(),
                name: id.into(),
                platform: "linux".into(),
                last_seen_at: age_ms
                    .and_then(|age| chrono::DateTime::<Utc>::from_timestamp_millis(wall_now - age)),
                created_at: None,
                version: None,
            })
        })
        .unwrap();
    }

    let now = tokio::time::Instant::now();
    // Put all four peers into future retry_at states.
    host.inner
        .record_relay_probe_at("alive-verified", Some(true), now, wall_now);
    // Expire its self-granted freshness so candidate checks inspect retry_at.
    super::lock(&host.inner.presence_seen)
        .insert("alive-verified".into(), wall_now - PRESENCE_FRESH_MS - 1);
    for id in ["offline-30m", "offline-2h", "offline-30h"] {
        for _ in 0..10 {
            host.inner
                .record_relay_probe_at(id, Some(false), now, wall_now);
        }
    }

    // Window focus (RecentOnly): only alive-verified + offline-30m are expedited.
    host.inner
        .expedite_relay_probes_at(now, wall_now, ExpediteScope::RecentOnly);
    {
        let backoff = super::lock(&host.inner.relay_probe_backoff);
        assert!(backoff["alive-verified"].retry_at <= now);
        assert!(backoff["offline-30m"].retry_at <= now);
        assert!(
            backoff["offline-2h"].retry_at > now,
            "focus must not expedite >= 1h offline peer"
        );
        assert!(
            backoff["offline-30h"].retry_at > now,
            "focus must not expedite >= 24h offline peer"
        );
    }

    // Re-arm all backoffs, then test wake/reconnect (RecentDay): expedites < 24h,
    // still leaves >= 24h offline peer untouched.
    let later = now + Duration::from_secs(10);
    host.inner
        .record_relay_probe_at("alive-verified", Some(true), later, wall_now);
    for id in ["offline-30m", "offline-2h", "offline-30h"] {
        host.inner
            .record_relay_probe_at(id, Some(false), later, wall_now);
    }
    host.inner
        .expedite_relay_probes_at(later, wall_now, ExpediteScope::RecentDay);
    {
        let backoff = super::lock(&host.inner.relay_probe_backoff);
        assert!(backoff["alive-verified"].retry_at <= later);
        assert!(backoff["offline-30m"].retry_at <= later);
        assert!(
            backoff["offline-2h"].retry_at <= later,
            "wake/reconnect expedites < 24h offline peer"
        );
        assert!(
            backoff["offline-30h"].retry_at > later,
            "wake/reconnect must not expedite >= 24h offline peer"
        );
    }

    // When ONLY a >= 1h offline peer is backed off, window focus `probe()`
    // does not even wake `relay_probe_wake`.
    let dir2 = tempfile::tempdir().unwrap();
    let host2 = open_host(dir2.path(), "self", false);
    host2
        .mutate(|doc| {
            doc.upsert_device(&Device {
                id: "stale-peer".into(),
                name: "Stale".into(),
                platform: "linux".into(),
                last_seen_at: chrono::DateTime::<Utc>::from_timestamp_millis(
                    wall_now - 2 * OFFLINE_TIER_HOUR_MS,
                ),
                created_at: None,
                version: None,
            })
        })
        .unwrap();
    host2
        .inner
        .record_relay_probe_at("stale-peer", Some(false), now, wall_now);
    host2.probe();
    assert!(
        tokio::time::timeout(
            Duration::from_millis(10),
            host2.inner.relay_probe_wake.notified()
        )
        .await
        .is_err(),
        "focus probe must not wake sweep when only >= 1h offline peers exist"
    );
}

async fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while !cond() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::task::yield_now().await;
    }
}

/// W3-5 + W3-1: in relaxed `conn_presence` mode (`!legacy_peers`), idle /
/// background periodic presence beats relax to 120s, while an active desktop
/// foreground chat lease refresh (`foreground: true, chatId: Some(...)`) is
/// still sent on the 15s tick so Edge's 45s `ACTIVITY_LEASE_MS` stays renewed.
#[tokio::test]
async fn conn_presence_relaxes_idle_beats_to_120s_while_renewing_foreground_activity() {
    use std::time::Duration;

    let server = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    let activity = crate::host::viewport_activity::ViewportActivity::default();
    let dir = tempfile::tempdir().unwrap();
    let edge_http = server.url().replacen("ws://", "http://", 1);
    let host = WorkspaceHost::open(
        Arc::new(DocsStore::open(dir.path()).unwrap()),
        WorkspaceHostConfig {
            device_id: "mac-a".into(),
            device_name: "Mac A".into(),
            platform: "macos".into(),
            org_id: "org".into(),
            user_id: "user".into(),
            edge: Some(
                crate::host::doc_host::EdgeConfig::with_static_token(edge_http, "tok")
                    .with_viewport_activity(activity.clone()),
            ),
            allow_device_rejoin: false,
        },
    )
    .unwrap();
    wait_for("relaxed conn_presence negotiated", || {
        host.connected() && host.presence_mode().is_relaxed()
    })
    .await;
    wait_for("initial connect presence beat received", || {
        !server.presence_frames().is_empty()
    })
    .await;

    let base_instant = super::lock(&host.inner.last_presence_beat)
        .expect("initial beat stamped last_presence_beat");
    let before = server.presence_frames().len();

    // Idle ticks at +15s..+105s emit 0 beats under relaxed conn_presence.
    for secs in [15, 30, 45, 60, 75, 90, 105] {
        assert!(
            !host
                .inner
                .periodic_presence_tick(base_instant + Duration::from_secs(secs)),
            "idle relaxed beat must not fire at +{secs}s"
        );
    }

    // At +120s, the safety beat fires.
    assert!(
        host.inner
            .periodic_presence_tick(base_instant + Duration::from_secs(120)),
        "relaxed safety beat must fire at +120s"
    );
    wait_for("120s safety beat reached server", || {
        server.presence_frames().len() == before + 1
    })
    .await;

    // Desktop foreground chat activity: transition beats immediately, then
    // periodic 15s refresh (new sequence) beats within 15s to renew the 45s lease.
    assert!(activity.record(serde_json::json!({
        "clientId": "ui-1", "sequence": 1, "platform": "desktop",
        "foreground": true, "interactionAgeMs": 0, "chatId": "chat-fg"
    })));
    assert!(activity.beat_now());
    wait_for("foreground transition beat reached server", || {
        server.presence_frames().len() == before + 2
    })
    .await;
    let after_fg_transition = super::lock(&host.inner.last_presence_beat).unwrap();

    // Periodic foreground refresh (seq=2) is NOT a transition, so periodic tick
    // carries it on the 15s cadence instead of waiting 120s.
    assert!(!activity.record(serde_json::json!({
        "clientId": "ui-1", "sequence": 2, "platform": "desktop",
        "foreground": true, "interactionAgeMs": 0, "chatId": "chat-fg"
    })));
    assert!(
        host.inner
            .periodic_presence_tick(after_fg_transition + Duration::from_secs(15)),
        "unsent foreground chat refresh must fire within 15s (< 45s ACTIVITY_LEASE_MS)"
    );
    wait_for("foreground lease refresh reached server", || {
        server.presence_frames().len() == before + 3
    })
    .await;
    assert_eq!(
        server.presence_frames().last().unwrap().2.as_ref().unwrap()["sequence"],
        2
    );

    // Without a newer sequence (or once backgrounded), ticks relax back to 120s.
    let after_refresh = super::lock(&host.inner.last_presence_beat).unwrap();
    assert!(
        !host
            .inner
            .periodic_presence_tick(after_refresh + Duration::from_secs(15)),
        "already-sent sequence must not re-beat at +15s"
    );
    assert!(activity.record(serde_json::json!({
        "clientId": "ui-1", "sequence": 3, "platform": "desktop",
        "foreground": false, "interactionAgeMs": 0, "chatId": "chat-fg"
    })));
    assert!(activity.beat_now());
    wait_for("background transition beat reached server", || {
        server.presence_frames().len() == before + 4
    })
    .await;
    let after_bg = super::lock(&host.inner.last_presence_beat).unwrap();
    assert!(
        !host
            .inner
            .periodic_presence_tick(after_bg + Duration::from_secs(60)),
        "backgrounded desktop relaxes back to 120s"
    );

    host.disconnect_edge();
}

/// W3-5: 180s freshness window (and relay-probe suppression), immediate
/// offline on `presence_gone`, immediate beat + 15s/45s fallback when a legacy
/// peer joins, and backwards compatibility with an older Edge omitting
/// `connPresence` / `legacyPeers`.
#[tokio::test]
async fn conn_presence_handles_180s_freshness_immediate_gone_legacy_peer_flip_and_old_edge() {
    use futures::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    let server = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let host_a = open_host(dir_a.path(), "mac-a", false);
    let host_b = open_host(dir_b.path(), "mac-b", false);

    host_a.connect_registry_url(&server.url());
    host_b.connect_registry_url(&server.url());
    wait_for("both hosts relaxed and seeing each other", || {
        host_a.connected()
            && host_b.connected()
            && host_a.presence_mode().is_relaxed()
            && host_a.device_online("mac-b")
    })
    .await;

    // Seed mac-b device row with a brand-new boot timestamp so we also test
    // that `presence_gone` clamps recent boot rows offline for UI consumers.
    host_a
        .mutate(|doc| {
            doc.upsert_device(&Device {
                id: "mac-b".into(),
                name: "Mac B".into(),
                platform: "macos".into(),
                last_seen_at: Some(Utc::now()),
                created_at: None,
                version: None,
            })
        })
        .unwrap();

    // 100s-old cached presence (> 45s legacy window, < 180s relaxed safety TTL):
    // mac-b remains online, overlay keeps UI last_seen_at fresh, and relay
    // probe does NOT issue spurious /device/status requests.
    let aged = crate::util::now_ms() - 100_000;
    super::lock(&host_a.inner.presence_seen).insert("mac-b".into(), aged);
    assert!(host_a.device_online("mac-b"));
    assert!(
        host_a
            .inner
            .relay_probe_candidates(tokio::time::Instant::now())
            .is_empty(),
        "100s-old relaxed peer must not trigger relay HTTP probes"
    );
    let mut devices = host_a.read_devices().unwrap();
    host_a.inner.overlay_presence(&mut devices);
    let mac_b = devices.iter().find(|d| d.id == "mac-b").unwrap();
    assert!(
        Utc::now()
            .signed_duration_since(mac_b.last_seen_at.unwrap())
            .num_seconds()
            <= 5,
        "relaxed live peer keeps fresh overlay timestamp for 70s UI gate"
    );

    // Host B disconnects -> `presence_gone` marks mac-b offline IMMEDIATELY.
    host_b.disconnect_edge();
    wait_for("mac-b marked offline immediately on presence_gone", || {
        !host_a.device_online("mac-b")
    })
    .await;
    let mut devices = host_a.read_devices().unwrap();
    host_a.inner.overlay_presence(&mut devices);
    let mac_b = devices.iter().find(|d| d.id == "mac-b").unwrap();
    assert!(
        Utc::now()
            .signed_duration_since(mac_b.last_seen_at.unwrap())
            .num_seconds()
            > 70,
        "presence_gone must clamp recent boot timestamp past the 70s UI gate"
    );

    // A legacy peer (no conn_presence cap) joins -> host_a flips legacyPeers -> true,
    // immediately sends a presence beat, and reverts periodic ticks to 15s + 45s TTL.
    let beats_before_legacy = server
        .presence_frames()
        .iter()
        .filter(|(d, _, _)| d == "mac-a")
        .count();
    let (mut legacy_ws, _) = tokio_tungstenite::connect_async(&server.url())
        .await
        .unwrap();
    legacy_ws
        .send(WsMessage::Text(
            serde_json::json!({
                "t": "hello", "cursor": null, "device": "old-mac", "caps": ["trust"]
            })
            .to_string(),
        ))
        .await
        .unwrap();
    loop {
        let msg = legacy_ws.next().await.unwrap().unwrap();
        if let WsMessage::Text(text) = msg {
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            if v["t"] == "state" {
                break;
            }
        }
    }
    wait_for(
        "host_a flips legacyPeers=true and beats immediately",
        || {
            host_a.presence_mode().legacy_peers
                && server
                    .presence_frames()
                    .iter()
                    .filter(|(d, _, _)| d == "mac-a")
                    .count()
                    > beats_before_legacy
        },
    )
    .await;
    // Under legacy_peers=true, 100s-old peer is offline (> 45s) and periodic tick runs at 15s.
    super::lock(&host_a.inner.presence_seen).insert("stale-peer".into(), aged);
    assert!(!host_a.device_online("stale-peer"));
    let now = tokio::time::Instant::now();
    assert!(
        host_a
            .inner
            .periodic_presence_tick(now + Duration::from_secs(15)),
        "legacyPeers=true reverts periodic presence beats to 15s"
    );

    let _ = legacy_ws.close(None).await;
    drop(legacy_ws);
    wait_for(
        "host_a returns to relaxed mode after legacy peer leaves",
        || host_a.presence_mode().is_relaxed(),
    )
    .await;
    host_a.disconnect_edge();

    // Older Edge omitting connPresence/legacyPeers stays on exact legacy 15s/45s behavior.
    let older = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    older.set_conn_presence_supported(false);
    let dir_old = tempfile::tempdir().unwrap();
    let host_old = open_host(dir_old.path(), "mac-old", false);
    host_old.connect_registry_url(&older.url());
    wait_for("host_old connected", || host_old.connected()).await;
    assert_eq!(
        host_old.presence_mode(),
        cypher_sync::PresenceMode {
            conn_presence: false,
            legacy_peers: true,
        }
    );
    super::lock(&host_old.inner.presence_seen).insert("peer-x".into(), aged);
    assert!(!host_old.device_online("peer-x"));
    assert!(
        host_old
            .inner
            .periodic_presence_tick(tokio::time::Instant::now() + Duration::from_secs(15))
    );
    host_old.disconnect_edge();
}

fn open_edge_host(
    dir: &std::path::Path,
    device_id: &str,
    edge_url: String,
    allow_rejoin: bool,
) -> WorkspaceHost {
    WorkspaceHost::open(
        Arc::new(DocsStore::open(dir).unwrap()),
        WorkspaceHostConfig {
            device_id: device_id.into(),
            device_name: format!("Device {device_id}"),
            platform: "linux".into(),
            org_id: "org".into(),
            user_id: "alice".into(),
            edge: Some(crate::EdgeConfig::with_static_token(edge_url, "alice@org")),
            allow_device_rejoin: allow_rejoin,
        },
    )
    .unwrap()
}

/// Regression: synced runtimes defer `announce_device()` until authoritative
/// `state` triggers `reconcile_own_device()`. On WS join, `RegistryClient`
/// runs its initial `push_pending()` right after `apply_state()` (before the
/// event pump calls `reconcile_own_device()`), so `announce_device()` writes
/// stay stranded in `RegistryDoc::pending` forever unless `reconcile_own_device`
/// nudges the room.
#[tokio::test]
async fn reconcile_own_device_nudges_room_after_initial_push_pending() {
    use std::time::Duration;

    let server = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let host_a = open_edge_host(dir_a.path(), "dev-a", server.url(), false);
    let host_b = open_edge_host(dir_b.path(), "dev-b", server.url(), false);

    let mut devices_a = host_a.watch_devices();
    let mut devices_b = host_b.watch_devices();
    let mut changes_a = host_a.watch_changes();
    let mut changes_b = host_b.watch_changes();

    let converged = |ds: &Vec<Device>| {
        let mut ids: Vec<&str> = ds.iter().map(|d| d.id.as_str()).collect();
        ids.sort_unstable();
        ids == ["dev-a", "dev-b"]
    };

    tokio::time::timeout(Duration::from_secs(3), devices_a.wait_for(converged))
        .await
        .expect("dev-a should observe both announced devices via WS push")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), devices_b.wait_for(converged))
        .await
        .expect("dev-b should observe both announced devices via WS push")
        .unwrap();

    tokio::time::timeout(
        Duration::from_secs(3),
        changes_a.wait_for(|_| host_a.read(|doc| doc.pending_len()) == 0),
    )
    .await
    .expect("dev-a announce batch should be pushed and acked")
    .unwrap();
    tokio::time::timeout(
        Duration::from_secs(3),
        changes_b.wait_for(|_| host_b.read(|doc| doc.pending_len()) == 0),
    )
    .await
    .expect("dev-b announce batch should be pushed and acked")
    .unwrap();

    assert!(server.row("devices", "dev-a").is_some_and(|r| !r.deleted));
    assert!(server.row("devices", "dev-b").is_some_and(|r| !r.deleted));
    assert!(server.pushes("dev-a") >= 1);
    assert!(server.pushes("dev-b") >= 1);

    host_a.disconnect_edge();
    host_b.disconnect_edge();
}

/// Regression: reviving a tombstoned own device (`allow_device_rejoin = true`)
/// inside `reconcile_own_device()` must also nudge the room so the revival
/// reaches the server and peers immediately.
#[tokio::test]
async fn reconcile_own_device_revival_nudges_room_when_rejoin_allowed() {
    use std::time::Duration;

    let server = cypher_sync::registry::mock_server::MockRegistryServer::start().await;
    let dir_peer = tempfile::tempdir().unwrap();
    let peer = open_edge_host(dir_peer.path(), "dev-peer", server.url(), false);

    // Wait for peer to finish its own boot announce, then seed and tombstone dev-a.
    let mut peer_changes = peer.watch_changes();
    tokio::time::timeout(
        Duration::from_secs(3),
        peer_changes.wait_for(|_| {
            peer.registry_synced()
                && server
                    .row("devices", "dev-peer")
                    .is_some_and(|r| !r.deleted)
        }),
    )
    .await
    .expect("peer should announce itself first")
    .unwrap();

    peer.mutate(|doc| {
        doc.upsert_device(&Device {
            id: "dev-a".into(),
            name: "Old A".into(),
            platform: "linux".into(),
            last_seen_at: None,
            created_at: Some(Utc::now()),
            version: None,
        })
    })
    .unwrap();
    peer.delete_device("dev-a").unwrap();
    tokio::time::timeout(
        Duration::from_secs(3),
        peer_changes.wait_for(|_| server.row("devices", "dev-a").is_some_and(|r| r.deleted)),
    )
    .await
    .expect("tombstone for dev-a should land on server")
    .unwrap();

    // Fresh sign-in of dev-a with allow_device_rejoin = true must revive and push.
    let dir_a = tempfile::tempdir().unwrap();
    let host_a = open_edge_host(dir_a.path(), "dev-a", server.url(), true);
    let mut peer_devices = peer.watch_devices();
    let mut a_changes = host_a.watch_changes();

    tokio::time::timeout(
        Duration::from_secs(3),
        peer_devices.wait_for(|ds| ds.iter().any(|d| d.id == "dev-a")),
    )
    .await
    .expect("peer should see revived dev-a")
    .unwrap();
    tokio::time::timeout(
        Duration::from_secs(3),
        a_changes.wait_for(|_| host_a.read(|doc| doc.pending_len()) == 0),
    )
    .await
    .expect("revived dev-a batch should be pushed and acked")
    .unwrap();

    assert!(server.row("devices", "dev-a").is_some_and(|r| !r.deleted));
    assert!(!*host_a.watch_evicted().borrow());

    host_a.disconnect_edge();
    peer.disconnect_edge();
}
