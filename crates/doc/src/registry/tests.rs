//! RegistryDoc unit tests. The merge cases run the shared vectors in
//! `protocol/vectors/registry-core-v1.json`, which the TypeScript and Swift
//! mirrors run too (`protocol/README.md`). The typed-API cases cover the reads
//! and writes the engine's workspace host makes through RegistryDoc.

use super::core::{encode_hlc, hlc_newer};
use super::*;
use cypher_proto::{
    HarnessId, SandboxLevel, SessionStatus, SubagentRun, SubagentRunMode, SubagentRunStatus,
};

fn ts(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or(DateTime::UNIX_EPOCH)
}

fn hlc_by(ms: i64, device: &str) -> String {
    encode_hlc(ms, 0, device)
}

fn applied(row: Option<&RegistryRow>, op: &RowOp) -> RegistryRow {
    let (next, changed) = apply_op(row, op);
    assert!(changed, "expected op to change the row");
    next.expect("row after change")
}

// ── merge semantics (protocol/vectors/registry-core-v1.json) ───────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Vectors {
    final_tombstones: Vec<String>,
    encode_hlc: Vec<EncodeHlcVector>,
    hlc_newer: Vec<HlcNewerVector>,
    apply_op: Vec<ApplyOpVector>,
    max_clock: Vec<MaxClockVector>,
    row_to_seed_op: Vec<SeedOpVector>,
    convergence: Vec<ConvergenceVector>,
}

#[derive(Deserialize)]
struct EncodeHlcVector {
    name: String,
    ms: i64,
    counter: u32,
    device: String,
    hlc: String,
}

#[derive(Deserialize)]
struct HlcNewerVector {
    name: String,
    a: String,
    b: Option<String>,
    newer: bool,
}

#[derive(Deserialize)]
struct ApplyOpVector {
    name: String,
    row: Option<RegistryRow>,
    steps: Vec<ApplyOpStep>,
}

#[derive(Deserialize)]
struct ApplyOpStep {
    op: RowOp,
    changed: bool,
    row: Option<RegistryRow>,
}

#[derive(Deserialize)]
struct MaxClockVector {
    name: String,
    row: RegistryRow,
    hlc: Option<String>,
}

#[derive(Deserialize)]
struct SeedOpVector {
    name: String,
    row: RegistryRow,
    op: RowOp,
}

#[derive(Deserialize)]
struct ConvergenceVector {
    name: String,
    prefix: Vec<RowOp>,
    permute: Vec<RowOp>,
    row: RegistryRow,
}

fn vectors() -> Vectors {
    serde_json::from_str(include_str!(
        "../../../../protocol/vectors/registry-core-v1.json"
    ))
    .expect("registry-core vectors parse")
}

fn permutations(ops: &[RowOp]) -> Vec<Vec<RowOp>> {
    if ops.is_empty() {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for i in 0..ops.len() {
        let mut rest = ops.to_vec();
        let first = rest.remove(i);
        for mut tail in permutations(&rest) {
            tail.insert(0, first.clone());
            out.push(tail);
        }
    }
    out
}

#[test]
fn shared_vectors_encode_hlc() {
    for v in vectors().encode_hlc {
        assert_eq!(encode_hlc(v.ms, v.counter, &v.device), v.hlc, "{}", v.name);
    }
}

#[test]
fn shared_vectors_hlc_newer() {
    for v in vectors().hlc_newer {
        assert_eq!(hlc_newer(&v.a, v.b.as_deref()), v.newer, "{}", v.name);
    }
}

#[test]
fn shared_vectors_final_tombstones() {
    assert_eq!(vectors().final_tombstones, FINAL_TOMBSTONE_KINDS);
}

#[test]
fn shared_vectors_apply_op() {
    for v in vectors().apply_op {
        let mut row = v.row;
        for (i, step) in v.steps.into_iter().enumerate() {
            let (next, changed) = apply_op(row.as_ref(), &step.op);
            assert_eq!(changed, step.changed, "{} step {i}: changed", v.name);
            let expected = if step.changed { step.row } else { row };
            assert_eq!(next, expected, "{} step {i}: row", v.name);
            row = next;
        }
    }
}

#[test]
fn shared_vectors_max_clock() {
    for v in vectors().max_clock {
        assert_eq!(v.row.max_clock(), v.hlc.as_deref(), "{}", v.name);
    }
}

#[test]
fn shared_vectors_row_to_seed_op() {
    for v in vectors().row_to_seed_op {
        let op = row_to_seed_op(&v.row);
        assert_eq!(op, v.op, "{}: seed op", v.name);
        assert_eq!(
            apply_op(None, &op),
            (Some(v.row), true),
            "{}: re-seeded row",
            v.name
        );
    }
}

#[test]
fn shared_vectors_convergence() {
    for v in vectors().convergence {
        for order in permutations(&v.permute) {
            let mut row: Option<RegistryRow> = None;
            for op in v.prefix.iter().chain(&order) {
                let (next, _) = apply_op(row.as_ref(), op);
                row = next.or(row);
            }
            assert_eq!(row.as_ref(), Some(&v.row), "{}", v.name);
        }
    }
}

#[test]
fn hlc_clock_is_monotonic_across_regressions() {
    let mut clock = HlcClock::default();
    let a = clock.next(1_000, "d");
    let b = clock.next(500, "d"); // wall clock went backwards
    let c = clock.next(1_000, "d"); // and stalled
    assert!(b > a);
    assert!(c > b);
}

#[test]
fn wire_shapes_match_the_edge() {
    // The exact JSON the TS side produces/consumes (registry-core.ts).
    let op: RowOp = serde_json::from_value(json!({
        "kind": "chats", "id": "chat-1", "op": "upsert",
        "set": {"title": "hi", "gone": null},
        "hlc": "0000000001000-000000-dev-a",
        "clocks": {"title": "0000000002000-000000-dev-b"}
    }))
    .unwrap();
    assert_eq!(op.op, OpKind::Upsert);
    assert_eq!(op.clock_for("title"), "0000000002000-000000-dev-b");
    assert_eq!(op.clock_for("gone"), "0000000001000-000000-dev-a");
    let row: RegistryRow = serde_json::from_value(json!({
        "kind": "chats", "id": "chat-1", "seq": 7, "deleted": false,
        "fields": {"title": "hi"}, "clocks": {"title": "0000000001000-000000-dev-a"}
    }))
    .unwrap();
    assert_eq!(row.seq, 7);
    let back = serde_json::to_value(&row).unwrap();
    assert_eq!(back["delHlc"], Value::Null); // skipped, not "del_hlc"
    assert!(back.get("del_hlc").is_none());
    let del: RowOp = serde_json::from_value(json!({
        "kind": "chats", "id": "c", "op": "delete", "hlc": "0000000001000-000000-d"
    }))
    .unwrap();
    assert_eq!(del.op, OpKind::Delete);
}

// ── cursor integrity ───────────────────────────────────────────────────────

#[test]
fn registry_broadcast_gap_holds_cursor() {
    let mut doc = RegistryDoc::new("dev-a");
    assert!(
        !doc.apply_rows(3, Vec::new()),
        "a broadcast over seq 1 and 2 must request resync"
    );
    assert_eq!(doc.cursor(), 0);

    assert!(doc.apply_rows(1, Vec::new()));
    assert_eq!(doc.cursor(), 1);
}

#[test]
fn registry_ack_does_not_jump_over_unreceived_rows() {
    let mut doc = RegistryDoc::new("dev-a");
    assert!(!doc.ack_batch("missing", 7));
    assert_eq!(
        doc.cursor(),
        0,
        "an ACK's sequence is not proof that intervening rows were received"
    );
}

#[test]
fn pre_integrity_snapshot_forces_one_full_resync_cursor() {
    let mut doc = RegistryDoc::new("dev-a");
    assert_eq!(
        doc.apply_state(7, true, 0, Vec::new()),
        StateOutcome::Replaced
    );
    assert_eq!(doc.cursor(), 7);

    let mut old: Value = serde_json::from_slice(&doc.to_bytes().unwrap()).unwrap();
    old["resyncEpoch"] = json!(0);
    let old_bytes = serde_json::to_vec(&old).unwrap();
    let restored = RegistryDoc::from_bytes(&old_bytes, "dev-a").unwrap();
    assert_eq!(restored.cursor(), 0);

    // A newly written snapshot carries the current epoch and retains its
    // actual cursor on the next load.
    let current = RegistryDoc::from_bytes(&restored.to_bytes().unwrap(), "dev-a").unwrap();
    assert_eq!(current.cursor(), 0);
}

// ── doc lifecycle ───────────────────────────────────────────────────────────

fn device(id: &str, name: &str) -> Device {
    Device {
        id: id.into(),
        name: name.into(),
        platform: "linux".into(),
        last_seen_at: Some(ts(1_000)),
        created_at: Some(ts(500)),
        version: Some("0.1.0".into()),
    }
}

fn chat(id: &str, device_id: &str) -> Chat {
    Chat {
        pinned: false,
        id: id.into(),
        device_id: device_id.into(),
        title: Some("First chat".into()),
        archived: false,
        cwd: Some("/tmp/repo".into()),
        branch: Some("main".into()),
        checkout_id: None,
        config: Some(ChatConfig {
            harness: HarnessId::Mock,
            model: Some("mock-1".into()),
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        }),
        last_message_preview: None,
        last_message_at: None,
        created_at: ts(2_000),
        harness_session_id: None,
        harness_session_cwd: None,
        space_id: None,
        last_seen_at: None,
        room_gen: None,
        child: None,
        bot: None,
        memory: None,
        started_by: None,
        runtime: None,
        encryption: None,
    }
}

fn space(id: &str, device_id: &str, path: &str) -> Space {
    Space {
        icon: None,
        color: None,
        pinned: false,
        id: id.into(),
        device_id: device_id.into(),
        path: path.into(),
        name: None,
        git_detected: false,
        git_checked_at: None,
        checkout_id: None,
        created_at: ts(1_500),
    }
}

fn session(chat_id: &str, device_id: &str, status: SessionStatus) -> Session {
    Session {
        chat_id: chat_id.into(),
        device_id: device_id.into(),
        status,
        started_at: Some(ts(3_000)),
        updated_at: ts(3_500),
        subagents: Vec::new(),
        context_usage: None,
        throughput: None,
        recovery: None,
        progress: None,
        notice: None,
        asking: None,
    }
}

/// Stand-in for the server: applies every pushable batch from `docs` to a row
/// table with the SAME merge fn, acks, and broadcasts merged rows to all.
fn server_round(
    server: &mut HashMap<(String, String), RegistryRow>,
    seq: &mut u64,
    docs: &mut [&mut RegistryDoc],
) {
    // Collect each doc's pushable batches first (server applies in order).
    let mut acks: Vec<(usize, String)> = Vec::new();
    let mut touched_all: Vec<RegistryRow> = Vec::new();
    let mut batches: Vec<(usize, PendingBatch)> = Vec::new();
    for (i, doc) in docs.iter_mut().enumerate() {
        for batch in doc.take_pushable() {
            batches.push((i, batch));
        }
    }
    for (i, batch) in batches {
        *seq += 1;
        let mut touched: Vec<RegistryRow> = Vec::new();
        for op in &batch.ops {
            let key = (op.kind.clone(), op.id.clone());
            let (next, changed) = apply_op(server.get(&key), op);
            if let Some(mut next) = next
                && changed
            {
                next.seq = *seq;
                server.insert(key, next.clone());
                touched.retain(|r| !(r.kind == next.kind && r.id == next.id));
                touched.push(next);
            }
        }
        acks.push((i, batch.batch));
        touched_all.extend(touched);
    }
    for doc in docs.iter_mut() {
        doc.apply_rows(*seq, touched_all.clone());
    }
    for (i, batch) in acks {
        docs[i].ack_batch(&batch, *seq);
    }
}

fn subagents() -> Vec<SubagentRun> {
    vec![SubagentRun {
        run_id: "run-1".into(),
        tool_call_id: Some("t1".into()),
        agent: "planner".into(),
        model: Some("anthropic/claude-sonnet-4".into()),
        task: "Plan the panel".into(),
        mode: SubagentRunMode::Async,
        status: SubagentRunStatus::Running,
        progress: Some("line 1".into()),
        started_at: 1000,
        updated_at: 2000,
        ended_at: None,
        child_chat_id: None,
    }]
}

/// Session `subagents` is a live projection on the row: non-empty writes
/// the JSON field, an empty snapshot deletes it (settled snapshots clear
/// the column), and old rows without the field read as empty.
#[test]
fn session_subagents_round_trip_and_clear() {
    let mut doc = RegistryDoc::new("dev-a");
    let mut s = session("chat-1", "dev-a", SessionStatus::Idle);
    s.subagents = subagents();
    doc.upsert_session(&s).unwrap();

    let read = doc.read_sessions().unwrap();
    assert_eq!(read[0].subagents, subagents());
    assert_eq!(read[0].status, SessionStatus::Idle);
    assert_eq!(read[0].started_at, Some(ts(3_000)));

    // Empty snapshot deletes the field; the row still reads back (empty).
    let mut cleared = session("chat-1", "dev-a", SessionStatus::Idle);
    cleared.subagents = Vec::new();
    doc.upsert_session(&cleared).unwrap();
    let read = doc.read_sessions().unwrap();
    assert!(read[0].subagents.is_empty());
    assert_eq!(read[0].status, SessionStatus::Idle);

    // A row that never had the field reads as empty (old-writer compat).
    let mut doc2 = RegistryDoc::new("dev-a");
    doc2.upsert_session(&session("chat-2", "dev-a", SessionStatus::Working))
        .unwrap();
    assert!(doc2.read_sessions().unwrap()[0].subagents.is_empty());
}

/// The harness lets a session's subagent list grow to 32 runs with 4 KiB of
/// progress each; the row is one op, which the Edge caps at 16 Ki. A session
/// with 21 runs wrote rows the Edge refused, so its status reached no other
/// device. The row carries a list that fits; what gives way first is what
/// other devices need least.
#[test]
fn a_session_row_with_many_subagents_fits_the_edge_op_cap() {
    let run = |n: i64, status: SubagentRunStatus| SubagentRun {
        run_id: format!("run-{n:02}-{}", "0".repeat(28)),
        tool_call_id: Some(format!("toolu_{n:02}_{}", "0".repeat(22))),
        agent: "reviewer".into(),
        model: Some("claude-bridge/claude-fable-5-1".into()),
        task: format!("Task {n}: {}", "审".repeat(480)),
        mode: SubagentRunMode::Async,
        status,
        progress: Some(format!("{}\nlast line of {n}", "p".repeat(3_000))),
        started_at: 1_000 + n,
        updated_at: 2_000 + n,
        ended_at: (status != SubagentRunStatus::Running).then_some(3_000 + n),
        child_chat_id: Some(format!("child-{n:02}-{}", "0".repeat(26))),
    };
    let mut doc = RegistryDoc::new("dev-a");
    let mut s = session("chat-1", "dev-a", SessionStatus::Working);
    s.subagents = (0..32)
        .map(|n| {
            run(
                n,
                if n % 8 == 7 {
                    SubagentRunStatus::Running
                } else {
                    SubagentRunStatus::Done
                },
            )
        })
        .collect();
    doc.upsert_session(&s).unwrap();

    let batches = doc.take_pushable();
    assert_eq!(batches.len(), 1, "the row is pushed");
    let op = &batches[0].ops[0];
    assert!(op_units(op) <= EDGE_OP_MAX_UNITS, "{} units", op_units(op));
    let read = doc.read_sessions().unwrap().remove(0).subagents;
    assert!(
        read.len() < 32 && read.len() >= 12,
        "{} runs kept",
        read.len()
    );
    // Every running one stays, and the settled ones dropped are the oldest.
    let running: Vec<&str> = read
        .iter()
        .filter(|r| r.status == SubagentRunStatus::Running)
        .map(|r| &r.run_id[..6])
        .collect();
    assert_eq!(running, ["run-07", "run-15", "run-23", "run-31"]);
    let kept: Vec<i64> = read.iter().map(|r| r.started_at - 1_000).collect();
    assert!(kept.windows(2).all(|w| w[0] < w[1]), "order kept: {kept:?}");
    let dropped = 32 - read.len() as i64;
    assert!(
        kept.iter().filter(|n| *n % 8 != 7).all(|n| *n >= dropped),
        "the oldest settled runs went first: {kept:?}"
    );
    for run in &read {
        assert!(run.task.chars().count() <= 120, "{}", run.task);
        assert!(run.task.starts_with("Task "));
        assert_eq!(
            run.progress.as_deref(),
            Some(format!("last line of {}", run.started_at - 1_000).as_str())
        );
    }

    // A list that fits is written as it is.
    let mut few = session("chat-2", "dev-a", SessionStatus::Working);
    few.subagents = (0..3).map(|n| run(n, SubagentRunStatus::Running)).collect();
    doc.upsert_session(&few).unwrap();
    let read = doc.read_sessions().unwrap();
    let read = read.iter().find(|s| s.chat_id == "chat-2").unwrap();
    assert_eq!(read.subagents, few.subagents);

    // Settled runs give way before running ones lose anything.
    let mut mixed = session("chat-3", "dev-a", SessionStatus::Working);
    mixed.subagents = (0..6)
        .map(|n| {
            run(
                n,
                if n < 4 {
                    SubagentRunStatus::Done
                } else {
                    SubagentRunStatus::Running
                },
            )
        })
        .collect();
    doc.upsert_session(&mixed).unwrap();
    let read = doc.read_sessions().unwrap();
    let read = &read
        .iter()
        .find(|s| s.chat_id == "chat-3")
        .unwrap()
        .subagents;
    assert_eq!(read.len(), 6);
    assert_eq!(read[4..], mixed.subagents[4..], "running runs untouched");
    assert!(read[..4].iter().all(|r| r.task.chars().count() <= 120));
}

/// A batch with an op over the Edge's cap is refused whole, and the Edge's
/// error names no batch: the client pushed it, and was refused, on every
/// connect for good. It is never pushed; it stays while the overlay still
/// reads something from it, and goes once the stored rows override it.
#[test]
fn a_write_the_edge_would_refuse_is_never_pushed_and_goes_once_overridden() {
    let mut doc = RegistryDoc::new("dev-a");
    // An oversize session write from an engine that didn't fit the list.
    let hlc = doc.next_hlc();
    let mut runs = subagents();
    runs[0].task = "x".repeat(EDGE_OP_MAX_UNITS);
    doc.pending.push(PendingBatch {
        batch: "b-oversize".into(),
        ops: vec![RowOp {
            kind: KIND_SESSIONS.into(),
            id: "chat-1".into(),
            op: OpKind::Upsert,
            set: Some(fields([
                ("chatId", json!("chat-1")),
                ("deviceId", json!("dev-a")),
                ("status", json!("working")),
                ("updatedAt", json!(3_500)),
                ("subagents", serde_json::to_value(&runs).unwrap()),
            ])),
            hlc,
            clocks: None,
        }],
        in_flight: false,
    });
    doc.upsert_chat(&chat("chat-2", "dev-a")).unwrap();

    // Only the sendable batch goes out, on this connection and the next.
    for _ in 0..2 {
        let pushed = doc.take_pushable();
        assert_eq!(pushed.len(), 1);
        assert_eq!(pushed[0].ops[0].kind, KIND_CHATS);
        doc.mark_disconnected();
    }
    assert_eq!(doc.pending_len(), 2, "kept: this device still shows it");
    assert_eq!(
        doc.read_sessions().unwrap()[0].status,
        SessionStatus::Working
    );

    // An engine before this fix had pushed it, so it was in flight (and so
    // not replaced) when a later write of the same row was queued. That one
    // reaches the server and comes back.
    doc.pending[0].in_flight = true;
    let mut server = HashMap::new();
    let mut seq = 0u64;
    doc.upsert_session(&session("chat-1", "dev-a", SessionStatus::Idle))
        .unwrap();
    assert_eq!(doc.pending_len(), 3);
    server_round(&mut server, &mut seq, &mut [&mut doc]);
    assert_eq!(doc.pending_len(), 1, "the sendable ones were acked");
    // The next connection: nothing reads the oversize write any more, so
    // it is retired instead of pushed.
    doc.mark_disconnected();
    assert!(doc.take_pushable().is_empty());
    assert_eq!(doc.pending_len(), 0);
    let read = doc.read_sessions().unwrap();
    assert_eq!(read[0].status, SessionStatus::Idle);
    assert!(read[0].subagents.is_empty());
}

/// Subagents ride the same registry rows as status — the OWNING host writes
/// (writer discipline), the peer sees the projection through the broadcast,
/// and a clear on the host converges to empty on both.
#[test]
fn session_subagents_sync_across_peers() {
    let mut a = RegistryDoc::new("dev-a");
    let mut b = RegistryDoc::new("dev-b");
    let mut live = session("chat-1", "dev-a", SessionStatus::Working);
    live.subagents = subagents();
    a.upsert_session(&live).unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut HashMap::new(), &mut 0, &mut docs);
    assert_eq!(a.read_sessions().unwrap()[0].subagents, subagents());
    assert_eq!(b.read_sessions().unwrap()[0].subagents, subagents());

    // Clear on the owning host propagates to the peer.
    let mut cleared = session("chat-1", "dev-a", SessionStatus::Working);
    cleared.subagents = Vec::new();
    a.upsert_session(&cleared).unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut HashMap::new(), &mut 0, &mut docs);
    assert!(a.read_sessions().unwrap()[0].subagents.is_empty());
    assert!(b.read_sessions().unwrap()[0].subagents.is_empty());
}

/// docs/design/cloud-delete.md "Tombstone-then-revive": a replica that
/// hasn't heard of a chat's delete still writes to it (its run claims the
/// chat again, reports its status), with clocks newer than the delete. The
/// chat's tombstone is final: the server, the deleting replica and the late
/// one all end with the chat and its session row deleted.
#[test]
fn a_replica_that_missed_a_chats_delete_cannot_bring_it_back() {
    let mut server = HashMap::new();
    let mut seq = 0;
    let mut a = RegistryDoc::new("dev-a");
    let mut b = RegistryDoc::new("dev-b");
    a.upsert_chat(&chat("chat-1", "dev-b")).unwrap();
    b.upsert_session(&session("chat-1", "dev-b", SessionStatus::Working))
        .unwrap();
    server_round(&mut server, &mut seq, &mut [&mut a, &mut b]);
    assert!(b.chat("chat-1").unwrap().is_some());

    a.delete_chat("chat-1").unwrap();
    // B's writes come after A's delete by every clock (B's clock starts
    // past any wall-clock stamp A made), and B pushes them before it has
    // received the delete.
    b.set_clock_for_tests(4_000_000_000_000);
    b.claim_chat("chat-1", Some("/w"), None, ts(5_000));
    b.upsert_session(&session("chat-1", "dev-b", SessionStatus::Idle))
        .unwrap();
    server_round(&mut server, &mut seq, &mut [&mut a, &mut b]);

    for (kind, id) in [("chats", "chat-1"), ("sessions", "chat-1")] {
        let row = &server[&(kind.to_string(), id.to_string())];
        assert!(row.deleted, "{kind}/{id} on the server: {row:?}");
    }
    for doc in [&a, &b] {
        assert!(doc.chat("chat-1").unwrap().is_none());
        assert!(doc.chat_is_tombstoned("chat-1"));
        assert!(
            doc.read_sessions()
                .unwrap()
                .iter()
                .all(|s| s.chat_id != "chat-1")
        );
    }
}

/// The context gauge rides the host's session row to its peers. A write
/// without a reading (a restarted host that hasn't measured yet) keeps the
/// stored gauge instead of blanking every other device's ring.
#[test]
fn session_context_usage_syncs_and_survives_a_readingless_write() {
    let usage = cypher_proto::ContextUsage {
        used: 124_000,
        size: 200_000,
    };
    let mut a = RegistryDoc::new("dev-a");
    let mut b = RegistryDoc::new("dev-b");
    let (mut server, mut seq) = (HashMap::new(), 0);
    let mut measured = session("chat-1", "dev-a", SessionStatus::Idle);
    measured.context_usage = Some(usage);
    a.upsert_session(&measured).unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    assert_eq!(b.read_sessions().unwrap()[0].context_usage, Some(usage));

    a.upsert_session(&session("chat-1", "dev-a", SessionStatus::Working))
        .unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    let row = &b.read_sessions().unwrap()[0];
    assert_eq!(row.status, SessionStatus::Working);
    assert_eq!(row.context_usage, Some(usage));
}

/// Throughput rides the host's Working row to its peers, and the settle
/// write (a row without a reading) clears it everywhere.
#[test]
fn session_throughput_syncs_and_clears_with_the_turn() {
    let reading = cypher_proto::Throughput {
        tokens_per_second: Some(52),
        average_tokens_per_second: Some(48),
        output_tokens: 3_400,
        sampled_at: ts(3_400),
    };
    let mut a = RegistryDoc::new("dev-a");
    let mut b = RegistryDoc::new("dev-b");
    let (mut server, mut seq) = (HashMap::new(), 0);
    let mut working = session("chat-1", "dev-a", SessionStatus::Working);
    working.throughput = Some(reading);
    a.upsert_session(&working).unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    assert_eq!(b.read_sessions().unwrap()[0].throughput, Some(reading));

    a.upsert_session(&session("chat-1", "dev-a", SessionStatus::Idle))
        .unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    let row = &b.read_sessions().unwrap()[0];
    assert_eq!(row.status, SessionStatus::Idle);
    assert_eq!(row.throughput, None);
}

/// A long turn's narrated progress rides the host's Working row to its peers
/// (every device's progress bar), and the settle write clears it.
#[test]
fn session_progress_syncs_and_clears_with_the_turn() {
    let reading = cypher_proto::RunProgress {
        percent: 40,
        current: "Wiring the UI".into(),
        next: vec!["Run tests".into()],
        steps_left: Some(2),
        stages: vec![cypher_proto::ProgressStage {
            label: "Wiring the UI".into(),
            percent: 30,
        }],
        planned: Some(3),
        updated_at: ts(3_400),
    };
    let mut a = RegistryDoc::new("dev-a");
    let mut b = RegistryDoc::new("dev-b");
    let (mut server, mut seq) = (HashMap::new(), 0);
    let mut working = session("chat-1", "dev-a", SessionStatus::Working);
    working.progress = Some(reading.clone());
    a.upsert_session(&working).unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    assert_eq!(b.read_sessions().unwrap()[0].progress, Some(reading));

    a.upsert_session(&session("chat-1", "dev-a", SessionStatus::Idle))
        .unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    assert_eq!(b.read_sessions().unwrap()[0].progress, None);
}

/// An extension notice rides the host's row to its peers (every device's
/// status strip), keeps riding the settle write, and a malformed one reads
/// as none without costing the row.
#[test]
fn session_notice_syncs_and_reads_leniently() {
    let notice = cypher_proto::SessionNotice {
        draft: None,
        level: cypher_proto::NoticeLevel::Warning,
        text: "Claude rate limit warning: 58% used (seven_day)".into(),
        at: ts(3_400),
    };
    let mut a = RegistryDoc::new("dev-a");
    let mut b = RegistryDoc::new("dev-b");
    let (mut server, mut seq) = (HashMap::new(), 0);
    let mut working = session("chat-1", "dev-a", SessionStatus::Working);
    working.notice = Some(notice.clone());
    a.upsert_session(&working).unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    assert_eq!(b.read_sessions().unwrap()[0].notice, Some(notice.clone()));

    let mut idle = session("chat-1", "dev-a", SessionStatus::Idle);
    idle.notice = Some(notice.clone());
    a.upsert_session(&idle).unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    assert_eq!(b.read_sessions().unwrap()[0].notice, Some(notice));

    let raw: super::rows::RawSession = serde_json::from_value(json!({
        "chatId": "chat-1",
        "deviceId": "dev-a",
        "status": "idle",
        "updatedAt": 1,
        "notice": {"level": "shout", "text": 3},
    }))
    .unwrap();
    assert_eq!(Session::from(raw).notice, None);
}

/// An open question rides the host's row to its peers in the shape of
/// `protocol/vectors/plan-asks-v1.json`, whatever the row's status, and a
/// row without one clears it; old rows and malformed values read as none.
#[test]
fn session_asking_syncs_and_clears() {
    let ask = cypher_proto::SessionAsk {
        request_id: "m1".into(),
        asked_at: 3_400,
        permission: Some(cypher_proto::PermissionPromptKind::Escalate),
        tone: None,
        asked_by: Some("reviewer".into()),
        from_chat_id: Some("child-1".into()),
        goal: None,
    };
    let mut a = RegistryDoc::new("dev-a");
    let mut b = RegistryDoc::new("dev-b");
    let (mut server, mut seq) = (HashMap::new(), 0);
    let mut idle = session("chat-1", "dev-a", SessionStatus::Idle);
    idle.asking = Some(ask.clone());
    a.upsert_session(&idle).unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    assert_eq!(b.read_sessions().unwrap()[0].asking, Some(ask.clone()));
    assert_eq!(
        serde_json::to_value(&ask).unwrap(),
        json!({"requestId": "m1", "askedAt": 3_400, "permission": "escalate",
               "askedBy": "reviewer", "fromChatId": "child-1"})
    );

    a.upsert_session(&session("chat-1", "dev-a", SessionStatus::Working))
        .unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    assert_eq!(b.read_sessions().unwrap()[0].asking, None);

    for asking in [json!(null), json!({"requestId": 3})] {
        let raw: super::rows::RawSession = serde_json::from_value(json!({
            "chatId": "chat-1", "deviceId": "dev-a", "status": "awaitingInput",
            "updatedAt": 1, "asking": asking,
        }))
        .unwrap();
        assert_eq!(Session::from(raw).asking, None);
    }
}

/// A context recovery under way rides the host's row to its peers (the
/// transcript spinner on every device), and a row without one ends it; a
/// malformed one reads as none without costing the row.
#[test]
fn session_recovery_syncs_and_clears() {
    let progress = cypher_proto::RecoveryProgress {
        stage: cypher_proto::RecoveryStage::WritingContext,
        trigger: "can't help".into(),
        matched_in: cypher_proto::RecoveryTriggerSource::Response,
        attempt: 1,
        started_at: ts(3_400),
    };
    let mut a = RegistryDoc::new("dev-a");
    let mut b = RegistryDoc::new("dev-b");
    let (mut server, mut seq) = (HashMap::new(), 0);
    let mut idle = session("chat-1", "dev-a", SessionStatus::Idle);
    idle.recovery = Some(progress.clone());
    a.upsert_session(&idle).unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    assert_eq!(b.read_sessions().unwrap()[0].recovery, Some(progress));

    a.upsert_session(&session("chat-1", "dev-a", SessionStatus::Working))
        .unwrap();
    let mut docs = [&mut a, &mut b];
    server_round(&mut server, &mut seq, &mut docs);
    assert_eq!(b.read_sessions().unwrap()[0].recovery, None);

    let raw: super::rows::RawSession = serde_json::from_value(json!({
        "chatId": "chat-1",
        "deviceId": "dev-a",
        "status": "idle",
        "updatedAt": 3_500,
        "recovery": {"stage": "someday"},
    }))
    .unwrap();
    let row = Session::from(raw);
    assert_eq!(row.status, SessionStatus::Idle);
    assert_eq!(row.recovery, None);
}

/// A malformed gauge (another writer's shape) reads as no reading; the
/// status row itself must survive.
#[test]
fn malformed_context_usage_keeps_the_session_row() {
    let raw: super::rows::RawSession = serde_json::from_value(json!({
        "chatId": "chat-1",
        "deviceId": "dev-a",
        "status": "idle",
        "updatedAt": 3_500,
        "contextUsage": {"used": "lots"},
        "throughput": {"outputTokens": "lots"},
    }))
    .unwrap();
    let row = Session::from(raw);
    assert_eq!(row.status, SessionStatus::Idle);
    assert_eq!(row.context_usage, None);
    assert_eq!(row.throughput, None);
}

#[test]
fn rows_round_trip_and_upsert_refreshes() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_device(&device("dev-a", "laptop")).unwrap();
    doc.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    doc.upsert_session(&session("chat-1", "dev-a", SessionStatus::Working))
        .unwrap();

    let state = doc.read_all().unwrap();
    assert_eq!(state.devices, vec![device("dev-a", "laptop")]);
    assert_eq!(state.chats, vec![chat("chat-1", "dev-a")]);
    assert_eq!(
        state.sessions,
        vec![session("chat-1", "dev-a", SessionStatus::Working)]
    );

    let mut updated = chat("chat-1", "dev-a");
    updated.title = None;
    updated.last_message_preview = Some("hello".into());
    updated.last_message_at = Some(ts(9_000));
    doc.upsert_chat(&updated).unwrap();
    let chats = doc.read_chats().unwrap();
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0].title, None);
    assert_eq!(chats[0].last_message_preview.as_deref(), Some("hello"));
}

#[test]
fn field_mutators_round_trip() {
    let mut ws = RegistryDoc::new("dev-a");
    ws.upsert_device(&device("dev-a", "laptop")).unwrap();
    ws.upsert_chat(&chat("chat-1", "dev-a")).unwrap();

    assert!(ws.rename_chat("chat-1", "Renamed").unwrap());
    assert!(ws.set_chat_archived("chat-1", true).unwrap());
    assert!(
        ws.set_chat_last_message("chat-1", "preview text", ts(5_000))
            .unwrap()
    );
    assert!(ws.rename_device("dev-a", "workstation").unwrap());
    assert!(ws.set_device_last_seen("dev-a", ts(6_000)).unwrap());
    assert!(!ws.rename_chat("nope", "x").unwrap());
    assert!(!ws.set_chat_archived("nope", true).unwrap());
    assert!(!ws.rename_device("nope", "x").unwrap());

    let chat = ws.chat("chat-1").unwrap().unwrap();
    assert_eq!(chat.title.as_deref(), Some("Renamed"));
    assert!(chat.archived);
    assert_eq!(chat.last_message_preview.as_deref(), Some("preview text"));
    assert_eq!(chat.last_message_at, Some(ts(5_000)));
    let dev = &ws.read_devices().unwrap()[0];
    assert_eq!(dev.name, "workstation");
    assert_eq!(dev.last_seen_at, Some(ts(6_000)));
}

fn home(device_id: &str, space_id: &str, cwd: &str, session: &str) -> ChatHome {
    ChatHome {
        device_id: device_id.into(),
        space_id: space_id.into(),
        cwd: cwd.into(),
        harness_session_id: session.into(),
        harness_session_cwd: cwd.into(),
    }
}

#[test]
fn rehome_chat_moves_location_fields_only() {
    let mut ws = RegistryDoc::new("dev-a");
    let mut row = chat("chat-1", "dev-a");
    row.space_id = Some("space-a".into());
    row.checkout_id = Some("checkout-a".into());
    row.harness_session_id = Some("/a/agent-sessions/s.jsonl".into());
    row.harness_session_cwd = Some("/tmp/repo".into());
    row.pinned = true;
    ws.upsert_chat(&row).unwrap();
    ws.rename_chat("chat-1", "Kept").unwrap();

    let to = home("dev-b", "space-b", "/srv/repo", "/b/agent-sessions/s.jsonl");
    assert!(ws.rehome_chat("chat-1", &to).unwrap());
    assert!(!ws.rehome_chat("nope", &to).unwrap());

    let moved = ws.chat("chat-1").unwrap().unwrap();
    assert_eq!(moved.device_id, "dev-b");
    assert_eq!(moved.space_id.as_deref(), Some("space-b"));
    assert_eq!(moved.cwd.as_deref(), Some("/srv/repo"));
    assert_eq!(moved.branch, None);
    assert_eq!(moved.checkout_id, None);
    assert_eq!(
        moved.harness_session_id.as_deref(),
        Some("/b/agent-sessions/s.jsonl")
    );
    assert_eq!(moved.harness_session_cwd.as_deref(), Some("/srv/repo"));
    assert_eq!(moved.title.as_deref(), Some("Kept"));
    assert!(moved.pinned);
    assert_eq!(moved.config, row.config);
}

/// Both ends of a migration write the same home; whichever clock wins, the
/// replicas agree.
#[test]
fn rehome_written_by_both_hosts_converges() {
    let mut a = RegistryDoc::new("dev-a");
    let mut b = RegistryDoc::new("dev-b");
    a.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut a, &mut b]);

    let to = home("dev-b", "space-b", "/srv/repo", "/b/s.jsonl");
    b.rehome_chat("chat-1", &to).unwrap();
    a.rehome_chat("chat-1", &to).unwrap();
    a.rename_chat("chat-1", "Renamed meanwhile").unwrap();
    server_round(&mut server, &mut seq, &mut [&mut a, &mut b]);

    let on_a = a.chat("chat-1").unwrap().unwrap();
    assert_eq!(on_a, b.chat("chat-1").unwrap().unwrap());
    assert_eq!(on_a.device_id, "dev-b");
    assert_eq!(on_a.cwd.as_deref(), Some("/srv/repo"));
    assert_eq!(on_a.title.as_deref(), Some("Renamed meanwhile"));
}

#[test]
fn delete_chat_tombstones_row_and_session() {
    let mut ws = RegistryDoc::new("dev-a");
    ws.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    ws.upsert_session(&session("chat-1", "dev-a", SessionStatus::Idle))
        .unwrap();
    assert!(ws.delete_chat("chat-1").unwrap());
    assert!(ws.read_chats().unwrap().is_empty());
    assert!(ws.read_sessions().unwrap().is_empty());
    assert!(!ws.delete_chat("chat-1").unwrap());
}

/// A chat deleted on another device reaches its host only as the row's
/// tombstone; the host's cleanup of the chat's permission files keys on it
/// (crates/engine/src/pi/forget.rs). Live, never-seen and revived rows are
/// not tombstoned.
#[test]
fn a_chat_deleted_elsewhere_reads_as_tombstoned_on_its_host() {
    let mut host = RegistryDoc::new("dev-a");
    let mut phone = RegistryDoc::new("dev-b");
    host.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    host.upsert_chat(&chat("chat-2", "dev-a")).unwrap();
    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut host, &mut phone]);
    assert!(!host.chat_is_tombstoned("chat-1"), "live");
    assert!(!host.chat_is_tombstoned("never-seen"));

    // This device's own delete counts before the server has it.
    let mut local = RegistryDoc::new("dev-a");
    local.upsert_chat(&chat("chat-9", "dev-a")).unwrap();
    local.delete_chat("chat-9").unwrap();
    assert!(local.chat_is_tombstoned("chat-9"));

    phone.delete_chat("chat-1").unwrap();
    assert!(!host.chat_is_tombstoned("chat-1"), "not synced yet");
    server_round(&mut server, &mut seq, &mut [&mut host, &mut phone]);
    assert!(host.chat_is_tombstoned("chat-1"));
    assert!(!host.chat_is_tombstoned("chat-2"), "the other chat stays");
    assert_eq!(
        host.read_chats()
            .unwrap()
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        ["chat-2"]
    );

    // An upsert newer than the delete brings nothing back: a chat's
    // tombstone is final (FINAL_TOMBSTONE_KINDS).
    phone.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    server_round(&mut server, &mut seq, &mut [&mut host, &mut phone]);
    assert!(host.chat_is_tombstoned("chat-1"));
    assert!(host.chat("chat-1").unwrap().is_none());
    assert!(phone.chat("chat-1").unwrap().is_none());
}

#[test]
fn spaces_round_trip_and_mutate() {
    let mut ws = RegistryDoc::new("dev-a");
    ws.upsert_space(&space("sp-1", "dev-a", "/home/u/project"))
        .unwrap();
    let row = ws.space("sp-1").unwrap().expect("row exists");
    assert_eq!(row.display_name(), "project");
    assert!(!row.git_detected);

    assert!(ws.rename_space("sp-1", Some("My Project")).unwrap());
    assert_eq!(
        ws.space("sp-1").unwrap().unwrap().display_name(),
        "My Project"
    );
    assert!(ws.rename_space("sp-1", None).unwrap());
    assert_eq!(ws.space("sp-1").unwrap().unwrap().display_name(), "project");

    assert!(
        ws.set_space_git("sp-1", true, Some("checkout-abc"), ts(4_000))
            .unwrap()
    );
    let row = ws.space("sp-1").unwrap().unwrap();
    assert!(row.git_detected);
    assert_eq!(row.checkout_id.as_deref(), Some("checkout-abc"));
    assert_eq!(row.git_checked_at, Some(ts(4_000)));

    assert!(!ws.rename_space("nope", Some("x")).unwrap());
    assert!(!ws.set_space_git("nope", true, None, ts(1)).unwrap());
}

/// The additive Cypher-owned child metadata rides the registry chat row too
/// (the workspace mirror is the Loro doc; the registry is the synced row
/// store): a child chat round-trips through the registry and survives a
/// peer sync, while old rows read `child: None`.
#[test]
fn child_chat_metadata_round_trips_through_registry() {
    use cypher_proto::{ChildAgentProfile, ChildChat, SubagentRunMode};
    let mut ws = RegistryDoc::new("dev-a");
    let mut child = chat("child-1", "dev-a");
    child.child = Some(ChildChat {
        parent_chat_id: "parent-1".into(),
        parent_run_id: "run-1".into(),
        agent: "planner".into(),
        task: "Plan the panel".into(),
        mode: SubagentRunMode::Async,
        tool_call_id: None,
        profile: ChildAgentProfile {
            read_only: false,
            system_prompt: "You are the planner.".into(),
            tools: vec!["read".into(), "bash".into()],
            model: None,
            thinking: None,
        },
    });
    ws.upsert_chat(&child).unwrap();
    let read = ws.chat("child-1").unwrap().unwrap();
    assert!(read.is_child());
    assert_eq!(read.parent_chat_id(), Some("parent-1"));
    assert_eq!(read.child, child.child);
    // A plain chat reads child: None.
    ws.upsert_chat(&chat("plain", "dev-a")).unwrap();
    assert_eq!(ws.chat("plain").unwrap().unwrap().child, None);
}

#[test]
fn chat_seen_is_monotonic() {
    let mut ws = RegistryDoc::new("dev-a");
    ws.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    assert!(ws.set_chat_seen("chat-1", ts(5_000)).unwrap());
    assert_eq!(
        ws.chat("chat-1").unwrap().unwrap().last_seen_at,
        Some(ts(5_000))
    );
    // Older stamps are ignored without a write.
    let before = ws.pending_len();
    assert!(ws.set_chat_seen("chat-1", ts(4_000)).unwrap());
    assert_eq!(ws.pending_len(), before);
    assert_eq!(
        ws.chat("chat-1").unwrap().unwrap().last_seen_at,
        Some(ts(5_000))
    );
    assert!(!ws.set_chat_seen("nope", ts(1)).unwrap());
}

#[test]
fn two_docs_converge_through_a_server() {
    let mut a = RegistryDoc::new("dev-a");
    let mut b = RegistryDoc::new("dev-b");
    a.upsert_device(&device("dev-a", "laptop")).unwrap();
    a.upsert_chat(&chat("chat-a", "dev-a")).unwrap();
    a.upsert_session(&session("chat-a", "dev-a", SessionStatus::Working))
        .unwrap();
    b.upsert_device(&device("dev-b", "vps")).unwrap();
    b.upsert_chat(&chat("chat-b", "dev-b")).unwrap();

    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut a, &mut b]);

    let sa = a.read_all().unwrap();
    let sb = b.read_all().unwrap();
    assert_eq!(sa, sb);
    assert_eq!(
        sa.devices.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
        vec!["dev-a", "dev-b"]
    );
    assert_eq!(
        sa.chats.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        vec!["chat-a", "chat-b"]
    );
    assert_eq!(sa.sessions.len(), 1);
    assert_eq!(a.pending_len(), 0);
    assert_eq!(b.pending_len(), 0);

    // Concurrent same-field rename settles identically on both.
    a.rename_chat("chat-a", "from a").unwrap();
    b.rename_chat("chat-a", "from b").unwrap();
    server_round(&mut server, &mut seq, &mut [&mut a, &mut b]);
    let title_a = a.chat("chat-a").unwrap().unwrap().title;
    let title_b = b.chat("chat-a").unwrap().unwrap().title;
    assert_eq!(title_a, title_b);
    assert!(matches!(
        title_a.as_deref(),
        Some("from a") | Some("from b")
    ));
}

/// The command plane outruns the registry channel: the host's
/// claim-on-first-command lands with NEWER clocks than the viewer's earlier
/// `createChat`. The claim writes only the fields it knows, so the viewer's
/// `config`/`title` must still land on merge (a full-row claim's `Null`
/// writes deleted them — the missing-harness-icon clobber).
#[test]
fn late_create_chat_config_survives_a_prior_claim() {
    let mut viewer = RegistryDoc::new("dev-viewer");
    let mut host = RegistryDoc::new("dev-a");

    // Viewer writes the real row first (older clocks)…
    viewer.upsert_chat(&chat("chat-race", "dev-a")).unwrap();
    // …then the host claims the same chat before that row reaches it. (Real
    // claims trail by whole seconds; the sleep keeps the HLCs out of the
    // same-millisecond device-id tiebreak.)
    std::thread::sleep(std::time::Duration::from_millis(2));
    host.claim_chat("chat-race", Some("/tmp/repo"), Some("space-1"), ts(9_000));

    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut viewer, &mut host]);

    for doc in [&viewer, &host] {
        let merged = doc.chat("chat-race").unwrap().expect("merged row");
        // Claimed fields (newer clocks) stand…
        assert_eq!(merged.device_id, "dev-a");
        assert_eq!(merged.space_id.as_deref(), Some("space-1"));
        // …and the fields the claim never wrote come from the createChat.
        assert_eq!(merged.config, chat("chat-race", "dev-a").config);
        assert_eq!(merged.title.as_deref(), Some("First chat"));
    }
}

#[test]
fn delete_space_cascades_and_converges() {
    let mut a = RegistryDoc::new("dev-a");
    a.upsert_space(&space("sp-1", "dev-a", "/tmp/one")).unwrap();
    a.upsert_space(&space("sp-2", "dev-a", "/tmp/two")).unwrap();
    let mut in_space = chat("chat-1", "dev-a");
    in_space.space_id = Some("sp-1".into());
    let mut other = chat("chat-2", "dev-a");
    other.space_id = Some("sp-2".into());
    a.upsert_chat(&in_space).unwrap();
    a.upsert_chat(&other).unwrap();
    a.upsert_session(&session("chat-1", "dev-a", SessionStatus::Working))
        .unwrap();
    let mut b = RegistryDoc::new("dev-b");
    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut a, &mut b]);
    assert_eq!(a.read_all().unwrap(), b.read_all().unwrap());

    let deleted = a.delete_space("sp-1").unwrap();
    assert!(deleted.existed);
    assert_eq!(deleted.chat_ids, vec!["chat-1".to_string()]);
    // Overlay hides the cascade locally before the server even sees it.
    assert_eq!(a.read_spaces().unwrap().len(), 1);
    server_round(&mut server, &mut seq, &mut [&mut a, &mut b]);

    for ws in [&a, &b] {
        let state = ws.read_all().unwrap();
        assert_eq!(
            state
                .spaces
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["sp-2"]
        );
        assert_eq!(
            state
                .chats
                .iter()
                .map(|c| c.id.as_str())
                .collect::<Vec<_>>(),
            vec!["chat-2"]
        );
        assert!(state.sessions.is_empty());
    }
    let again = b.delete_space("sp-1").unwrap();
    assert!(!again.existed);
    assert!(again.chat_ids.is_empty());
}

#[test]
fn delete_device_unpairs_without_touching_spaces_or_chats() {
    let mut a = RegistryDoc::new("dev-a");
    a.upsert_device(&device("dev-a", "laptop")).unwrap();
    a.upsert_device(&device("dev-b", "vps")).unwrap();
    a.upsert_space(&space("sp-b", "dev-b", "/tmp/b")).unwrap();
    let mut hosted = chat("chat-b", "dev-b");
    hosted.space_id = Some("sp-b".into());
    a.upsert_chat(&hosted).unwrap();
    a.upsert_session(&session("chat-b", "dev-b", SessionStatus::Working))
        .unwrap();
    let mut b = RegistryDoc::new("dev-b");
    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut a, &mut b]);
    assert_eq!(a.read_all().unwrap(), b.read_all().unwrap());

    let deleted = a.delete_device("dev-b").unwrap();
    assert!(deleted.existed);
    assert_eq!(a.read_devices().unwrap().len(), 1);
    server_round(&mut server, &mut seq, &mut [&mut a, &mut b]);

    for ws in [&a, &b] {
        let state = ws.read_all().unwrap();
        assert_eq!(
            state
                .devices
                .iter()
                .map(|d| d.id.as_str())
                .collect::<Vec<_>>(),
            vec!["dev-a"]
        );
        assert_eq!(state.spaces.len(), 1);
        assert_eq!(state.chats.len(), 1);
        assert_eq!(state.sessions.len(), 1);
    }
    assert!(b.device_is_tombstoned("dev-b"));
    let again = b.delete_device("dev-b").unwrap();
    assert!(!again.existed);
}

#[test]
fn drop_pending_device_writes_prevents_revival() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_device(&device("dev-a", "laptop")).unwrap();
    assert_eq!(doc.pending_len(), 1);
    doc.drop_pending_device_writes("dev-a");
    assert_eq!(doc.pending_len(), 0);
    assert!(doc.read_devices().unwrap().is_empty());
}

#[test]
fn persistence_round_trips_rows_pending_and_cursor() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    // Half-sync: authoritative row + one unacked rename.
    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut doc]);
    doc.rename_chat("chat-1", "unacked").unwrap();
    assert_eq!(doc.pending_len(), 1);

    let bytes = doc.to_bytes().unwrap();
    let restored = RegistryDoc::from_bytes(&bytes, "dev-a").unwrap();
    assert_eq!(restored.cursor(), doc.cursor());
    assert_eq!(restored.pending_len(), 1);
    assert_eq!(restored.read_all().unwrap(), doc.read_all().unwrap());
    assert_eq!(
        restored.chat("chat-1").unwrap().unwrap().title.as_deref(),
        Some("unacked")
    );
}

#[test]
fn items_round_trip_rows_pending_and_cursor() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    doc.upsert_chat(&chat("chat-2", "dev-a")).unwrap();
    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut doc]);
    doc.rename_chat("chat-1", "unacked").unwrap();

    let items = doc.to_items().unwrap();
    assert_eq!(items.len(), 2 + 2, "meta + pending + one item per row");
    let restored = RegistryDoc::from_items(items, "dev-a").unwrap().unwrap();
    assert_eq!(restored.cursor(), doc.cursor());
    assert_eq!(restored.pending_len(), 1);
    assert_eq!(restored.read_all().unwrap(), doc.read_all().unwrap());
    assert!(
        RegistryDoc::from_items(Vec::new(), "dev-a")
            .unwrap()
            .is_none(),
        "no meta item: nothing stored in item form"
    );
}

#[test]
fn one_row_change_touches_one_row_item() {
    let mut doc = RegistryDoc::new("dev-a");
    for id in ["chat-1", "chat-2", "chat-3"] {
        doc.upsert_chat(&chat(id, "dev-a")).unwrap();
    }
    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut doc]);
    let before: HashMap<_, _> = doc.to_items().unwrap().into_iter().collect();
    doc.rename_chat("chat-2", "renamed").unwrap();
    server_round(&mut server, &mut seq, &mut [&mut doc]);
    let changed: Vec<String> = doc
        .to_items()
        .unwrap()
        .into_iter()
        .filter(|(key, bytes)| before.get(key) != Some(bytes))
        .map(|(key, _)| key)
        .collect();
    assert_eq!(
        changed.len(),
        2,
        "meta (cursor) + the renamed row: {changed:?}"
    );
    assert!(changed.contains(&"meta".to_string()));
    assert!(changed.iter().any(|key| key.ends_with("/chat-2")));
}

#[test]
fn unsent_heartbeats_coalesce_instead_of_piling_up() {
    let mut doc = RegistryDoc::new("dev-a");
    let mut session = session("chat-1", "dev-a", SessionStatus::Working);
    for beat in 0..100 {
        session.updated_at = ts(1_000 + beat);
        doc.upsert_session(&session).unwrap();
    }
    assert_eq!(
        doc.pending_len(),
        1,
        "each full-row upsert overrides the last"
    );
    assert_eq!(
        doc.read_sessions().unwrap()[0].updated_at,
        ts(1_099),
        "the newest write survives"
    );

    // A batch already on the wire stays until its ACK; the next beat queues.
    let in_flight = doc.take_pushable();
    assert_eq!(in_flight.len(), 1);
    session.updated_at = ts(2_000);
    doc.upsert_session(&session).unwrap();
    assert_eq!(doc.pending_len(), 2);
}

#[test]
fn coalescing_keeps_writes_a_newer_op_does_not_cover() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    // A partial update (title only) never shadows the creating upsert.
    doc.rename_chat("chat-1", "one").unwrap();
    assert_eq!(doc.pending_len(), 2);
    // The same partial field set again shadows the earlier rename only.
    doc.rename_chat("chat-1", "two").unwrap();
    assert_eq!(doc.pending_len(), 2);
    // A different row is never touched.
    doc.upsert_chat(&chat("chat-2", "dev-a")).unwrap();
    assert_eq!(doc.pending_len(), 3);

    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut doc]);
    let chats = doc.read_chats().unwrap();
    assert_eq!(chats.len(), 2);
    assert_eq!(
        doc.chat("chat-1").unwrap().unwrap().title.as_deref(),
        Some("two")
    );
}

#[test]
fn coalescing_keeps_a_create_a_pending_update_still_needs() {
    // Create, then a partial update, then an upsert that covers the create
    // but not the update: dropping the create would leave the update with no
    // row to apply to, and its fields would vanish.
    let fields = |pairs: &[(&str, Value)]| {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<serde_json::Map<String, Value>>()
    };
    let mut row = vec![
        ("id", json!("cn-1")),
        ("botId", json!("b")),
        ("createdAt", json!(1)),
        (
            "peer",
            json!({"roomId": "r", "name": "n", "ownerName": "o"}),
        ),
    ];
    let mut doc = RegistryDoc::new("dev-a");
    doc.put_record("botConnections", "cn-1", fields(&row))
        .unwrap();
    doc.update_record(
        "botConnections",
        "cn-1",
        fields(&[("replyMode", json!("off"))]),
    )
    .unwrap();
    row.push(("lastExchangeAt", json!(5)));
    doc.put_record("botConnections", "cn-1", fields(&row))
        .unwrap();
    let shown = doc.record("botConnections", "cn-1").unwrap();
    assert_eq!(shown["replyMode"], json!("off"));
    assert_eq!(shown["lastExchangeAt"], json!(5));
    assert!(doc.settle_pending_locally());
    assert_eq!(doc.record("botConnections", "cn-1").unwrap(), shown);
}

#[test]
fn settling_locally_folds_pending_into_rows() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    doc.rename_chat("chat-1", "titled").unwrap();
    doc.upsert_chat(&chat("chat-2", "dev-a")).unwrap();
    doc.delete_chat("chat-2").unwrap();
    let shown = doc.read_all().unwrap();
    assert!(doc.settle_pending_locally());
    assert_eq!(doc.pending_len(), 0);
    assert_eq!(
        doc.read_all().unwrap(),
        shown,
        "settling changes nothing visible"
    );
    assert!(!doc.settle_pending_locally(), "nothing left to fold");
}

#[test]
fn state_frames_delta_replace_and_reseed() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    let mut server = HashMap::new();
    let mut seq = 0u64;
    server_round(&mut server, &mut seq, &mut [&mut doc]);
    assert_eq!(doc.cursor(), seq);

    // Delta: a row someone else pushed.
    let remote = applied(
        None,
        &RowOp {
            kind: "chats".into(),
            id: "chat-9".into(),
            op: OpKind::Upsert,
            set: Some(
                [
                    ("id".to_string(), json!("chat-9")),
                    ("deviceId".to_string(), json!("dev-b")),
                    ("createdAt".to_string(), json!(1)),
                ]
                .into(),
            ),
            hlc: hlc_by(50, "dev-b"),
            clocks: None,
        },
    );
    let outcome = doc.apply_state(seq + 1, false, 0, vec![remote.clone()]);
    assert_eq!(outcome, StateOutcome::Delta);
    assert_eq!(doc.read_chats().unwrap().len(), 2);
    assert_eq!(doc.cursor(), seq + 1);

    // Full replace at a newer seq drops rows the server no longer has…
    // …except it re-seeds rows the server never saw. Here the server returns
    // only chat-9, so chat-1 (authoritative locally) re-seeds.
    let outcome = doc.apply_state(seq + 2, true, 0, vec![remote]);
    assert_eq!(outcome, StateOutcome::Reseeded);
    assert!(doc.pending_len() > 0);
    let seeded = doc
        .chat("chat-1")
        .unwrap()
        .expect("kept via reseed overlay");
    assert_eq!(seeded.device_id, "dev-a");

    // Server behind us (wiped): local rows kept, reseed enqueued.
    let mut fresh = RegistryDoc::new("dev-a");
    fresh.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    let mut server2 = HashMap::new();
    let mut seq2 = 0u64;
    server_round(&mut server2, &mut seq2, &mut [&mut fresh]);
    assert_eq!(fresh.pending_len(), 0);
    let outcome = fresh.apply_state(0, true, 0, vec![]);
    assert_eq!(outcome, StateOutcome::Reseeded);
    assert!(fresh.pending_len() > 0);
    assert_eq!(fresh.read_chats().unwrap().len(), 1);
}

#[test]
fn reconnect_replay_is_idempotent() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_chat(&chat("chat-1", "dev-a")).unwrap();
    let mut server = HashMap::new();
    let mut seq = 0u64;
    // Push once, but the ack is "lost": simulate by applying to the server
    // without acking the doc.
    let batches = doc.take_pushable();
    for batch in &batches {
        seq += 1;
        for op in &batch.ops {
            let key = (op.kind.clone(), op.id.clone());
            let (next, changed) = apply_op(server.get(&key), op);
            if let Some(mut next) = next
                && changed
            {
                next.seq = seq;
                server.insert(key, next);
            }
        }
    }
    // Reconnect: batches become pushable again and re-apply as no-ops.
    doc.mark_disconnected();
    let replay = doc.take_pushable();
    assert_eq!(replay.len(), batches.len());
    for batch in &replay {
        for op in &batch.ops {
            let key = (op.kind.clone(), op.id.clone());
            let (_, changed) = apply_op(server.get(&key), op);
            assert!(!changed, "replayed op must be a no-op");
        }
    }
}

#[test]
fn pins_survive_overlay_read_all_and_snapshot() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_chat(&chat("c1", "dev-a")).unwrap();
    assert!(doc.set_chat_pinned("c1", true).unwrap());
    assert!(doc.chat("c1").unwrap().unwrap().pinned, "overlay pin");
    let all = doc.read_all().unwrap();
    assert!(all.chats[0].pinned, "read_all pin");
    let bytes = doc.to_bytes().unwrap();
    let again = RegistryDoc::from_bytes(&bytes, "dev-a").unwrap();
    assert!(again.chat("c1").unwrap().unwrap().pinned, "snapshot pin");
    doc.upsert_space(&space("s1", "dev-a", "/repo")).unwrap();
    assert!(doc.set_space_pinned("s1", true).unwrap());
    assert!(doc.space("s1").unwrap().unwrap().pinned, "space pin");
    assert!(doc.set_space_pinned("s1", false).unwrap());
    assert!(!doc.space("s1").unwrap().unwrap().pinned, "space unpin");
    assert!(!doc.set_chat_pinned("missing", true).unwrap());
    assert!(
        doc.set_space_appearance("s1", Some("rocket"), Some("blue"))
            .unwrap()
    );
    let styled = doc.space("s1").unwrap().unwrap();
    assert_eq!(styled.icon.as_deref(), Some("rocket"));
    assert_eq!(styled.color.as_deref(), Some("blue"));
    assert!(doc.set_space_appearance("s1", None, None).unwrap());
    let plain = doc.space("s1").unwrap().unwrap();
    assert_eq!((plain.icon, plain.color), (None, None));
}

fn bot(id: &str, chat_id: &str) -> Bot {
    Bot {
        id: id.into(),
        name: "Billing bot".into(),
        icon: Some("rocket".into()),
        color: None,
        host_device_id: "dev-a".into(),
        chat_id: chat_id.into(),
        instructions: None,
        scope: cypher_proto::BotScope {
            projects: cypher_proto::ProjectGrant::Selected {
                space_ids: vec!["s1".into()],
            },
            ..Default::default()
        },
        capabilities: Default::default(),
        paused: false,
        created_at: ts(4_000),
        plans: Default::default(),
        session_choice: Default::default(),
        topics: Default::default(),
        bot_room_id: None,
        migrated_at: None,
    }
}

#[test]
fn bots_round_trip_update_and_survive_a_snapshot() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_bot(&bot("b1", "c1")).unwrap();
    assert_eq!(doc.read_all().unwrap().bots, vec![bot("b1", "c1")]);
    let update = BotUpdate {
        name: Some("Release bot".into()),
        icon: Some(None),
        scope: Some(cypher_proto::BotScope {
            projects: cypher_proto::ProjectGrant::All,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(doc.update_bot("b1", &update).unwrap());
    assert!(!doc.update_bot("missing", &update).unwrap());
    let again = RegistryDoc::from_bytes(&doc.to_bytes().unwrap(), "dev-a").unwrap();
    let edited = again.bot("b1").unwrap().unwrap();
    assert_eq!(edited.name, "Release bot");
    assert_eq!(edited.icon, None);
    assert_eq!(edited.scope.projects, cypher_proto::ProjectGrant::All);
    assert_eq!(edited.chat_id, "c1", "untouched fields keep their values");
}

#[test]
fn transfer_bot_host_and_memory_store_host_round_trip_atomically() {
    use cypher_proto as p;
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_bot(&bot("b1", "c1")).unwrap();
    let store_id = p::MemoryScope::Workspace {
        bot_id: "b1".into(),
    }
    .store_id("");
    let fields = serde_json::json!({
        "id": store_id,
        "scope": p::MemoryScope::Workspace { bot_id: "b1".into() },
        "hostDeviceId": "dev-a",
        "createdAt": 1_000,
    })
    .as_object()
    .unwrap()
    .clone();
    doc.put_record(p::KIND_MEMORY_STORES, &store_id, fields)
        .unwrap();

    assert!(doc.set_bot_room_id("b1", "room-1").unwrap());
    assert_eq!(
        doc.bot("b1").unwrap().unwrap().bot_room_id.as_deref(),
        Some("room-1")
    );
    assert!(!doc.set_bot_room_id("missing", "room-1").unwrap());
    assert!(!doc.set_memory_store_host("mem-w-missing", "dev-b").unwrap());

    let new_scope = p::BotScope {
        projects: p::ProjectGrant::All,
        ..Default::default()
    };
    assert!(
        doc.transfer_bot_host(
            "b1",
            "dev-b",
            "c2",
            99_000,
            Some("room-2"),
            Some(&new_scope),
        )
        .unwrap()
    );
    assert!(doc.set_memory_store_host(&store_id, "dev-b").unwrap());

    let reloaded = RegistryDoc::from_bytes(&doc.to_bytes().unwrap(), "dev-b").unwrap();
    let moved = reloaded.bot("b1").unwrap().unwrap();
    assert_eq!(moved.host_device_id, "dev-b");
    assert_eq!(moved.chat_id, "c2");
    assert_eq!(moved.migrated_at, Some(99_000));
    assert_eq!(moved.bot_room_id.as_deref(), Some("room-2"));
    assert_eq!(moved.scope.projects, p::ProjectGrant::All);
    let moved_store: p::MemoryStore =
        serde_json::from_value(reloaded.record(p::KIND_MEMORY_STORES, &store_id).unwrap()).unwrap();
    assert_eq!(moved_store.host_device_id, "dev-b");
}

#[test]
fn deleting_a_bot_removes_its_chats_and_records() {
    use cypher_proto as p;
    let mut doc = RegistryDoc::new("dev-a");
    let mut own = chat("c1", "dev-a");
    own.bot = Some(p::BotChat::owner("b1"));
    doc.upsert_chat(&own).unwrap();
    let mut thread = chat("t1", "dev-a");
    thread.bot = Some(p::BotChat::thread(
        "b1",
        p::BotOrigin::Routine,
        p::BotThread::Routine {
            routine_id: "r1".into(),
        },
    ));
    doc.upsert_chat(&thread).unwrap();
    doc.upsert_chat(&chat("other", "dev-a")).unwrap();
    // A session one of its plans started: an ordinary session, listed in
    // the workspace while there is one.
    let mut worker = chat("worker", "dev-a");
    worker.started_by = Some(p::ChatStartedBy {
        bot_id: "b1".into(),
        work_id: Some("w1".into()),
    });
    doc.upsert_chat(&worker).unwrap();
    assert!(doc.chat("worker").unwrap().unwrap().is_workspace_session());
    doc.upsert_bot(&bot("b1", "c1")).unwrap();
    let mut note = serde_json::Map::new();
    for (k, v) in [
        ("id", json!("n1")),
        ("botId", json!("b1")),
        ("text", json!("x")),
        ("createdAt", json!(1)),
        ("updatedAt", json!(1)),
    ] {
        note.insert(k.into(), v);
    }
    doc.put_record(p::KIND_BOT_NOTES, "n1", note).unwrap();
    assert_eq!(
        doc.chat("c1").unwrap().unwrap().bot.unwrap().bot_id,
        "b1",
        "the chat marker round-trips"
    );
    assert_eq!(
        doc.delete_bot("b1").unwrap(),
        Some(vec!["c1".to_string(), "t1".to_string()])
    );
    assert_eq!(doc.delete_bot("b1").unwrap(), None);
    let all = doc.read_all().unwrap();
    assert!(all.bots.is_empty());
    assert_eq!(
        all.chats.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["other", "worker"]
    );
    assert!(doc.read_bot_records().notes.is_empty());
}

#[test]
fn an_unreadable_bot_scope_reads_as_empty() {
    let mut doc = RegistryDoc::new("dev-a");
    doc.upsert_bot(&bot("b1", "c1")).unwrap();
    let mut set = BTreeMap::new();
    set.insert("scope".into(), json!({"projects": {"mode": "everything"}}));
    doc.write(KIND_BOTS, "b1", OpKind::Update, set);
    let read = doc.bot("b1").unwrap().unwrap();
    assert_eq!(read.scope, cypher_proto::BotScope::default());
}

#[test]
fn bot_records_write_per_field_and_refuse_oversized_rows() {
    use cypher_proto as p;
    let mut doc = RegistryDoc::new("dev-a");
    let mut work = serde_json::Map::new();
    work.insert("id".into(), json!("w1"));
    work.insert("botId".into(), json!("b"));
    work.insert("title".into(), json!("Fix it"));
    work.insert("chatId".into(), json!("c"));
    work.insert("createdAt".into(), json!(1));
    work.insert("state".into(), json!("proposed"));
    doc.put_record(p::KIND_BOT_WORK, "w1", work).unwrap();
    // An owner device decides; the host's fields are untouched.
    let mut decision = serde_json::Map::new();
    decision.insert("decision".into(), json!({"approve": true, "at": 2}));
    assert!(doc.update_record(p::KIND_BOT_WORK, "w1", decision).unwrap());
    assert!(
        !doc.update_record(p::KIND_BOT_WORK, "nope", serde_json::Map::new())
            .unwrap()
    );
    let records = doc.read_bot_records();
    assert_eq!(records.work.len(), 1);
    assert_eq!(records.work[0].title, "Fix it");
    assert!(records.work[0].decision.as_ref().is_some_and(|d| d.approve));

    let mut huge = serde_json::Map::new();
    huge.insert("text".into(), json!("x".repeat(20_000)));
    assert!(doc.put_record(p::KIND_BOT_NOTES, "n", huge).is_err());
    assert!(doc.read_bot_records().notes.is_empty());

    doc.delete_records(p::KIND_BOT_WORK, &["w1".to_string()]);
    assert!(doc.read_bot_records().work.is_empty());
}

/// Custom commands (docs/design/commands.md §5.1): one `customCommands` row
/// each, written whole and read back as `CustomCommand`; a body at the cap
/// (8 KiB) fits a row, and the row's id is its scope and name.
#[test]
fn custom_commands_round_trip_and_fit_a_row() {
    use cypher_proto as p;
    let mut doc = RegistryDoc::new("dev-a");
    let command = |name: &str, scope: p::CommandScope, body: String| p::CustomCommand {
        id: p::CustomCommand::row_id(&scope, name),
        name: name.into(),
        description: "Review a file".into(),
        argument_hint: Some("file".into()),
        body,
        scope,
        created_at: 1,
        updated_at: 2,
    };
    let fields = |c: &p::CustomCommand| match serde_json::to_value(c).unwrap() {
        serde_json::Value::Object(map) => map,
        _ => unreachable!(),
    };
    let mine = command("review", p::CommandScope::You, "Review $1".into());
    let project = command(
        "ship",
        p::CommandScope::Project("space-1".into()),
        // The cap, in a script that takes three UTF-8 bytes a character and
        // one UTF-16 unit: well under the row's 14 Ki units.
        "审".repeat(p::CUSTOM_COMMAND_BODY_MAX / 3),
    );
    assert!(project.problem().is_none());
    doc.put_record(p::KIND_CUSTOM_COMMANDS, &mine.id, fields(&mine))
        .unwrap();
    doc.put_record(p::KIND_CUSTOM_COMMANDS, &project.id, fields(&project))
        .unwrap();
    let mut read: Vec<p::CustomCommand> = doc.read_records(p::KIND_CUSTOM_COMMANDS);
    read.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(read, vec![project.clone(), mine.clone()]);
    // An ASCII body at the cap fits too.
    let ascii = command(
        "big",
        p::CommandScope::You,
        "x".repeat(p::CUSTOM_COMMAND_BODY_MAX),
    );
    doc.put_record(p::KIND_CUSTOM_COMMANDS, &ascii.id, fields(&ascii))
        .unwrap();
    doc.delete_records(
        p::KIND_CUSTOM_COMMANDS,
        &[mine.id.clone(), ascii.id.clone()],
    );
    let left: Vec<p::CustomCommand> = doc.read_records(p::KIND_CUSTOM_COMMANDS);
    assert_eq!(left, vec![project]);
    // Bot records don't read the kind.
    assert!(doc.read_bot_records().notes.is_empty());
}

// ── sealed fields (docs/design/e2e-chats.md §6) ─────────────────────────────

mod sealed {
    use super::*;
    use cypher_e2e::{AccountKey, ContentKey, KeyRing, RowE2e, RowState};
    use std::sync::Arc;

    /// The engine's sealer, reduced: opens row keys with one ring.
    struct RingSealer(KeyRing);

    impl Sealer for RingSealer {
        fn keys(&self, kind: &str, id: &str, e2e: &RowE2e) -> RowKeys {
            let (read, _) = RowE2e::open_keys(&e2e.keys, &self.0, kind, id);
            let write = e2e
                .keys
                .last()
                .and_then(|last| read.iter().find(|key| key.id() == last.id).cloned());
            RowKeys { read, write }
        }
    }

    fn ring() -> (AccountKey, Arc<dyn Sealer>) {
        let ak = AccountKey::from_bytes(1, [7; 32]);
        let mut ring = KeyRing::default();
        ring.insert(ak.clone());
        (ak, Arc::new(RingSealer(ring)))
    }

    /// An encrypted chat on `doc`, its key minted under `ak`.
    fn encrypted_chat(doc: &mut RegistryDoc, ak: &AccountKey, id: &str) -> ContentKey {
        let (e2e, key) = RowE2e::mint(ak, "chats", id, RowState::On, Some(1));
        doc.upsert_chat(&chat(id, "dev-a")).unwrap();
        assert!(doc.set_row_e2e("chats", id, &e2e).unwrap());
        key
    }

    /// What a replica without the key (or a shipped client) receives.
    fn copy_rows(from: &RegistryDoc, kinds: &[&str], to: &mut RegistryDoc) {
        let mut rows = Vec::new();
        for kind in kinds {
            rows.extend(from.overlay_rows_raw_for_tests(kind));
        }
        to.apply_state(1, true, 0, rows);
    }

    #[test]
    fn an_encrypted_chat_row_travels_sealed_and_reads_plain() {
        let (ak, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer.clone());
        encrypted_chat(&mut doc, &ak, "c1");
        doc.rename_chat("c1", "Fix the login bug").unwrap();
        doc.set_chat_last_message("c1", "the token expires", ts(5_000))
            .unwrap();

        let raw = doc.raw_row("chats", "c1").unwrap();
        assert_eq!(raw.fields["title"], cypher_e2e::fields::CHAT_TITLE);
        assert!(
            raw.fields["titleSealed"]
                .as_str()
                .unwrap()
                .starts_with("e2e1:")
        );
        let wire = serde_json::to_string(&raw).unwrap();
        assert!(
            !wire.contains("login bug") && !wire.contains("token expires"),
            "{wire}"
        );

        let read = doc.chat("c1").unwrap().unwrap();
        assert_eq!(read.title.as_deref(), Some("Fix the login bug"));
        assert_eq!(
            read.last_message_preview.as_deref(),
            Some("the token expires")
        );
        assert!(doc.chat_encrypted("c1"));

        // Another device without the key reads the stand-ins.
        let mut other = RegistryDoc::new("dev-b");
        copy_rows(&doc, &["chats"], &mut other);
        let shown = other.chat("c1").unwrap().unwrap();
        assert_eq!(shown.title.as_deref(), Some(cypher_e2e::fields::CHAT_TITLE));
        // ... and with it, the plaintext.
        other.set_sealer(sealer);
        let shown = other.chat("c1").unwrap().unwrap();
        assert_eq!(shown.title.as_deref(), Some("Fix the login bug"));
    }

    #[test]
    fn the_chat_list_carries_each_rows_encryption_mark() {
        use cypher_proto::EncryptionMark;
        let (ak, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer);
        encrypted_chat(&mut doc, &ak, "on");
        let (converting, _) = RowE2e::mint(&ak, "chats", "conv", RowState::Converting, None);
        doc.upsert_chat(&chat("conv", "dev-a")).unwrap();
        assert!(doc.set_row_e2e("chats", "conv", &converting).unwrap());
        doc.upsert_chat(&chat("asked", "dev-a")).unwrap();
        assert!(doc.set_chat_encrypt_requested("asked", Some(9)).unwrap());
        doc.upsert_chat(&chat("plain", "dev-a")).unwrap();

        let marks: Vec<(String, Option<EncryptionMark>)> = doc
            .read_chats()
            .unwrap()
            .into_iter()
            .map(|c| (c.id, c.encryption))
            .collect();
        assert_eq!(
            marks,
            vec![
                ("asked".into(), Some(EncryptionMark::Requested)),
                ("conv".into(), Some(EncryptionMark::Converting)),
                ("on".into(), Some(EncryptionMark::On)),
                ("plain".into(), None),
            ]
        );
        // A cancelled request is plaintext again; an upsert from the chat's
        // own fields never writes the mark back.
        assert!(doc.set_chat_encrypt_requested("asked", None).unwrap());
        let mut on = doc.chat("on").unwrap().unwrap();
        assert!(on.encrypted());
        on.encryption = None;
        doc.upsert_chat(&on).unwrap();
        assert!(doc.chat("on").unwrap().unwrap().encrypted());
        assert_eq!(doc.chat("asked").unwrap().unwrap().encryption, None);
        // On the wire (WatchChats): a camelCase string, absent when plain.
        let wire = serde_json::to_value(doc.chat("conv").unwrap().unwrap()).unwrap();
        assert_eq!(wire["encryption"], "converting");
        let wire = serde_json::to_value(doc.chat("plain").unwrap().unwrap()).unwrap();
        assert!(wire.get("encryption").is_none());
    }

    #[test]
    fn a_plaintext_chat_is_unchanged() {
        let (_, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer);
        doc.upsert_chat(&chat("c1", "dev-a")).unwrap();
        doc.rename_chat("c1", "Plain title").unwrap();
        let raw = doc.raw_row("chats", "c1").unwrap();
        assert_eq!(raw.fields["title"], "Plain title");
        assert!(!raw.fields.contains_key("titleSealed"));
        assert!(!doc.chat_encrypted("c1"));
    }

    #[test]
    fn sessions_seal_under_their_chats_key() {
        let (ak, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer);
        encrypted_chat(&mut doc, &ak, "c1");
        let mut s = session("c1", "dev-a", SessionStatus::AwaitingInput);
        s.asking = Some(cypher_proto::SessionAsk {
            request_id: "q1".into(),
            asked_at: 9,
            permission: None,
            tone: None,
            asked_by: None,
            from_chat_id: None,
            goal: None,
        });
        s.subagents = vec![SubagentRun {
            run_id: "r1".into(),
            tool_call_id: Some("t1".into()),
            agent: "scout".into(),
            model: None,
            task: "find the secret plan".into(),
            mode: SubagentRunMode::Sync,
            status: SubagentRunStatus::Running,
            started_at: 1,
            updated_at: 2,
            ended_at: None,
            progress: Some("reading the secret plan".into()),
            child_chat_id: None,
        }];
        doc.upsert_session(&s).unwrap();
        let raw = doc.raw_row("sessions", "c1").unwrap();
        let wire = serde_json::to_string(&raw).unwrap();
        assert!(!wire.contains("secret plan"), "{wire}");
        assert_eq!(
            raw.fields["asking"],
            serde_json::json!({"requestId":"q1","askedAt":9})
        );
        assert_eq!(raw.fields["status"], "awaitingInput");
        let read = doc.read_sessions().unwrap();
        assert_eq!(read[0].subagents[0].task, "find the secret plan");
    }

    #[test]
    fn bot_records_seal_under_their_workspaces_key_even_on_partial_updates() {
        let (ak, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer);
        // The workspace row, encrypted.
        doc.put_record(
            "bots",
            "w1",
            serde_json::from_value(serde_json::json!({"id":"w1"})).unwrap(),
        )
        .unwrap();
        let (e2e, _) = RowE2e::mint(&ak, "bots", "w1", RowState::On, Some(1));
        doc.set_row_e2e("bots", "w1", &e2e).unwrap();
        doc.put_record(
            "botWork",
            "k1",
            serde_json::from_value(serde_json::json!({"id":"k1","botId":"w1","title":"Ship the rocket","state":"planning"}))
                .unwrap(),
        )
        .unwrap();
        doc.update_record(
            "botWork",
            "k1",
            serde_json::from_value(serde_json::json!({"summary":"rocket shipped"})).unwrap(),
        )
        .unwrap();
        let wire = serde_json::to_string(&doc.raw_row("botWork", "k1").unwrap()).unwrap();
        assert!(!wire.contains("rocket"), "{wire}");
        let read = doc.record("botWork", "k1").unwrap();
        assert_eq!(read["title"], "Ship the rocket");
        assert_eq!(read["summary"], "rocket shipped");
        assert_eq!(read["state"], "planning");
    }

    #[test]
    fn a_conversion_switches_the_row_and_seals_what_it_keys() {
        let (ak, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer);
        // A plaintext chat with a title, a session row with a task, and a
        // workspace with a plan.
        doc.upsert_chat(&chat("c1", "dev-a")).unwrap();
        doc.rename_chat("c1", "The quarterly numbers").unwrap();
        let mut s = session("c1", "dev-a", SessionStatus::AwaitingInput);
        s.subagents = vec![SubagentRun {
            run_id: "r1".into(),
            tool_call_id: None,
            agent: "scout".into(),
            model: None,
            task: "add up the quarterly numbers".into(),
            mode: SubagentRunMode::Sync,
            status: SubagentRunStatus::Running,
            started_at: 1,
            updated_at: 2,
            ended_at: None,
            progress: None,
            child_chat_id: None,
        }];
        doc.upsert_session(&s).unwrap();
        doc.put_record(
            "bots",
            "w1",
            serde_json::from_value(serde_json::json!({"id":"w1","name":"Finance desk"})).unwrap(),
        )
        .unwrap();
        doc.put_record(
            "botWork",
            "k1",
            serde_json::from_value(
                serde_json::json!({"id":"k1","botId":"w1","title":"Close the books","state":"planning"}),
            )
            .unwrap(),
        )
        .unwrap();

        // Keyed: still plaintext, the mark says converting.
        let (converting, _) = RowE2e::mint(&ak, "chats", "c1", RowState::Converting, None);
        doc.set_row_e2e("chats", "c1", &converting).unwrap();
        assert!(!doc.chat_encrypted("c1"));
        assert_eq!(
            doc.raw_row("chats", "c1").unwrap().fields["title"],
            "The quarterly numbers"
        );
        // A cancel before the switch drops the field.
        assert!(doc.clear_row_e2e("chats", "c1").unwrap());
        assert!(doc.row_e2e("chats", "c1").is_none());
        doc.set_row_e2e("chats", "c1", &converting).unwrap();

        // Switched: the row and its session travel sealed, read plain.
        assert!(doc.switch_row_on("chats", "c1", 42).unwrap());
        assert!(doc.chat_encrypted("c1"));
        let e2e = doc.row_e2e("chats", "c1").unwrap();
        assert_eq!((e2e.since, &e2e.keys), (Some(42), &converting.keys));
        let wire = serde_json::to_string(&doc.raw_row("chats", "c1").unwrap()).unwrap()
            + &serde_json::to_string(&doc.raw_row("sessions", "c1").unwrap()).unwrap();
        assert!(!wire.contains("quarterly"), "{wire}");
        assert_eq!(
            doc.chat("c1").unwrap().unwrap().title.as_deref(),
            Some("The quarterly numbers")
        );
        assert_eq!(
            doc.read_sessions().unwrap()[0].subagents[0].task,
            "add up the quarterly numbers"
        );
        // An `on` row is never cleared, and switching again is a no-op.
        assert!(!doc.clear_row_e2e("chats", "c1").unwrap());
        assert!(doc.switch_row_on("chats", "c1", 43).unwrap());
        assert_eq!(doc.row_e2e("chats", "c1").unwrap().since, Some(42));

        // A workspace: its name and every record naming it.
        let (ws, _) = RowE2e::mint(&ak, "bots", "w1", RowState::Converting, None);
        doc.set_row_e2e("bots", "w1", &ws).unwrap();
        assert!(doc.switch_row_on("bots", "w1", 50).unwrap());
        let wire = serde_json::to_string(&doc.raw_row("bots", "w1").unwrap()).unwrap()
            + &serde_json::to_string(&doc.raw_row("botWork", "k1").unwrap()).unwrap();
        assert!(
            !wire.contains("Finance") && !wire.contains("books"),
            "{wire}"
        );
        assert_eq!(
            doc.record("botWork", "k1").unwrap()["title"],
            "Close the books"
        );
        // Nothing is left to reseal.
        assert!(!doc.reseal_row("botWork", "k1"));
    }

    #[test]
    fn a_workspace_being_converted_makes_new_topics_encrypted() {
        struct Minting(AccountKey);
        impl Sealer for Minting {
            fn keys(&self, kind: &str, id: &str, e2e: &RowE2e) -> RowKeys {
                let mut ring = KeyRing::default();
                ring.insert(self.0.clone());
                RingSealer(ring).keys(kind, id, e2e)
            }
            fn new_row(
                &self,
                kind: &str,
                id: &str,
                inherited: bool,
                _requested: Option<bool>,
            ) -> Option<RowE2e> {
                inherited.then(|| RowE2e::mint(&self.0, kind, id, RowState::On, Some(1)).0)
            }
        }
        let ak = AccountKey::from_bytes(1, [7; 32]);
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(Arc::new(Minting(ak.clone())));
        doc.put_record(
            "bots",
            "w1",
            serde_json::from_value(serde_json::json!({"id":"w1"})).unwrap(),
        )
        .unwrap();
        let (ws, _) = RowE2e::mint(&ak, "bots", "w1", RowState::Converting, None);
        doc.set_row_e2e("bots", "w1", &ws).unwrap();
        let mut topic = chat("t2", "dev-a");
        topic.bot = Some(cypher_proto::BotChat::owner("w1"));
        doc.upsert_chat(&topic).unwrap();
        assert!(doc.chat_encrypted("t2"));
    }

    /// A plaintext workspace's new topic stays plaintext under an
    /// "encrypted" default (seen live, step 5: the topic came out encrypted
    /// and "Encrypt this workspace", a request on that topic, did nothing).
    /// A chat outside a workspace, and a workspace's first chat (written
    /// before its `bots` row), still follow the default.
    #[test]
    fn a_plaintext_workspaces_new_topic_follows_the_workspace_not_the_default() {
        struct Default(AccountKey);
        impl Sealer for Default {
            fn keys(&self, kind: &str, id: &str, e2e: &RowE2e) -> RowKeys {
                let mut ring = KeyRing::default();
                ring.insert(self.0.clone());
                RingSealer(ring).keys(kind, id, e2e)
            }
            // The account's default says "encrypted".
            fn new_row(
                &self,
                kind: &str,
                id: &str,
                inherited: bool,
                requested: Option<bool>,
            ) -> Option<RowE2e> {
                (inherited || requested.unwrap_or(true))
                    .then(|| RowE2e::mint(&self.0, kind, id, RowState::On, Some(1)).0)
            }
        }
        let ak = AccountKey::from_bytes(1, [7; 32]);
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(Arc::new(Default(ak.clone())));
        let in_workspace = |id: &str| {
            let mut topic = chat(id, "dev-a");
            topic.bot = Some(cypher_proto::BotChat::owner("w1"));
            topic
        };
        // The workspace's first chat comes before its `bots` row.
        doc.upsert_chat(&in_workspace("t1")).unwrap();
        assert!(doc.chat_encrypted("t1"));
        doc.put_record(
            "bots",
            "w1",
            serde_json::from_value(serde_json::json!({"id":"w1"})).unwrap(),
        )
        .unwrap();
        // A plaintext workspace: its next topic is plaintext.
        doc.upsert_chat(&in_workspace("t2")).unwrap();
        assert!(!doc.chat_encrypted("t2"));
        // An explicit choice still wins; a chat outside follows the default.
        doc.upsert_chat_with(
            &in_workspace("t3"),
            NewRow {
                from: None,
                encrypted: Some(true),
            },
        )
        .unwrap();
        assert!(doc.chat_encrypted("t3"));
        doc.upsert_chat(&chat("c1", "dev-a")).unwrap();
        assert!(doc.chat_encrypted("c1"));
        // Once the workspace is encrypted, its topics are.
        let (ws, _) = RowE2e::mint(&ak, "bots", "w1", RowState::On, Some(1));
        doc.set_row_e2e("bots", "w1", &ws).unwrap();
        doc.upsert_chat(&in_workspace("t4")).unwrap();
        assert!(doc.chat_encrypted("t4"));
    }

    #[test]
    fn without_the_key_sealed_fields_are_not_written_in_plaintext() {
        let (ak, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer);
        encrypted_chat(&mut doc, &ak, "c1");
        let mut other = RegistryDoc::new("dev-b");
        copy_rows(&doc, &["chats"], &mut other);
        other
            .rename_chat("c1", "Typed on a device without the key")
            .unwrap();
        other.set_chat_archived("c1", true).unwrap();
        let raw = other.raw_row("chats", "c1").unwrap();
        assert_ne!(raw.fields["title"], "Typed on a device without the key");
        assert_eq!(raw.fields["archived"], true);
    }

    fn detailed_ask(id: &str, by: &str) -> cypher_proto::SessionAsk {
        cypher_proto::SessionAsk {
            request_id: id.into(),
            asked_at: 9,
            permission: None,
            tone: None,
            asked_by: Some(by.into()),
            from_chat_id: None,
            goal: None,
        }
    }

    /// Clock starts (ms) past any wall-clock stamp, in this order: the
    /// restarted replica, then a device that writes after it.
    const RESTARTED_AT: i64 = 5_000_000_000_000;
    const LATER_WRITER_AT: i64 = 6_000_000_000_000;

    /// `dev-a` after a restart: its rows of encrypted chat `c1` (session
    /// asking `q1`), and no sealer yet.
    fn restarted_without_sealer() -> (RegistryDoc, Arc<dyn Sealer>) {
        let (ak, sealer) = ring();
        let mut before = RegistryDoc::new("dev-a");
        before.set_sealer(sealer.clone());
        encrypted_chat(&mut before, &ak, "c1");
        let mut s = session("c1", "dev-a", SessionStatus::AwaitingInput);
        s.asking = Some(detailed_ask("q1", "SECRET-ASKER"));
        before.upsert_session(&s).unwrap();
        let mut after = RegistryDoc::new("dev-a");
        copy_rows(&before, &["chats", "sessions"], &mut after);
        // The restarted replica's writes come after the copied rows (the
        // engine's clock persists with its snapshot): its clock starts
        // past any wall-clock stamp `before` made, the ordering fixed by
        // construction rather than by elapsed time.
        after.set_clock_for_tests(RESTARTED_AT);
        (after, sealer)
    }

    #[test]
    fn without_a_key_a_cleared_sealed_field_is_still_written() {
        let (mut doc, sealer) = restarted_without_sealer();
        assert_eq!(doc.sealed_unopened("sessions", "c1"), vec!["asking"]);
        doc.upsert_session(&session("c1", "dev-a", SessionStatus::Idle))
            .unwrap();
        assert!(doc.held_fields("sessions", "c1").is_empty());
        let raw = doc.raw_row("sessions", "c1").unwrap();
        // A null write deletes the field (a clocked write).
        assert!(
            raw.fields.get("asking").is_none_or(Value::is_null),
            "{raw:?}"
        );
        assert!(
            raw.fields.get("askingSealed").is_none_or(Value::is_null),
            "{raw:?}"
        );
        // Every reader, with the key or without, sees no question.
        assert_eq!(doc.read_sessions().unwrap()[0].asking, None);
        doc.set_sealer(sealer);
        assert_eq!(doc.read_sessions().unwrap()[0].asking, None);
        assert!(doc.sealed_unopened("sessions", "c1").is_empty());
    }

    #[test]
    fn without_a_key_a_value_waits_for_it_and_is_written_sealed() {
        let (mut doc, sealer) = restarted_without_sealer();
        let mut s = session("c1", "dev-a", SessionStatus::AwaitingInput);
        s.asking = Some(detailed_ask("q2", "LATE-ASKER"));
        doc.upsert_session(&s).unwrap();
        assert_eq!(doc.held_fields("sessions", "c1"), vec!["asking"]);
        let wire = serde_json::to_string(&doc.raw_row("sessions", "c1").unwrap()).unwrap();
        assert!(!wire.contains("LATE-ASKER"), "{wire}");
        // No key yet: nothing is written, and it stays held.
        assert_eq!(doc.write_held(), 0);
        assert_eq!(doc.held_fields("sessions", "c1"), vec!["asking"]);

        doc.set_sealer(sealer);
        assert!(doc.held_fields("sessions", "c1").is_empty());
        let raw = doc.raw_row("sessions", "c1").unwrap();
        assert!(
            raw.fields["askingSealed"]
                .as_str()
                .unwrap()
                .starts_with("e2e1:")
        );
        assert!(!serde_json::to_string(&raw).unwrap().contains("LATE-ASKER"));
        let asking = doc.read_sessions().unwrap()[0].asking.clone().unwrap();
        assert_eq!(asking.request_id, "q2");
        assert_eq!(asking.asked_by.as_deref(), Some("LATE-ASKER"));
    }

    #[test]
    fn a_later_write_of_the_field_replaces_what_was_held() {
        let (mut doc, sealer) = restarted_without_sealer();
        let mut s = session("c1", "dev-a", SessionStatus::AwaitingInput);
        s.asking = Some(detailed_ask("q2", "LATE-ASKER"));
        doc.upsert_session(&s).unwrap();
        s.asking = None;
        doc.upsert_session(&s).unwrap();
        assert!(doc.held_fields("sessions", "c1").is_empty());
        doc.set_sealer(sealer);
        assert_eq!(doc.read_sessions().unwrap()[0].asking, None);
    }

    #[test]
    fn a_held_value_loses_to_another_devices_newer_write() {
        let (mut doc, sealer) = restarted_without_sealer();
        let mut s = session("c1", "dev-a", SessionStatus::AwaitingInput);
        s.asking = Some(detailed_ask("q2", "LATE-ASKER"));
        doc.upsert_session(&s).unwrap();
        doc.settle_pending_locally();
        // A device with the key writes the field after the hold.
        let mut other = RegistryDoc::new("dev-b");
        other.set_sealer(sealer.clone());
        copy_rows(&doc, &["chats", "sessions"], &mut other);
        other.set_clock_for_tests(LATER_WRITER_AT);
        s.asking = Some(detailed_ask("q3", "NEWER-ASKER"));
        other.upsert_session(&s).unwrap();
        doc.apply_rows(2, vec![other.raw_row("sessions", "c1").unwrap()]);

        doc.set_sealer(sealer);
        assert!(doc.held_fields("sessions", "c1").is_empty());
        let asking = doc.read_sessions().unwrap()[0].asking.clone().unwrap();
        assert_eq!(asking.request_id, "q3");
    }

    #[test]
    fn a_row_written_back_as_read_without_the_key_keeps_its_sealed_values() {
        // A typed read-modify-write while the key is shut: the read gave
        // the question's stand-in; writing it back must not replace the
        // real question, now or once the key opens.
        let (mut doc, sealer) = restarted_without_sealer();
        let mut read = doc.read_sessions().unwrap().remove(0);
        assert_eq!(read.asking.as_ref().unwrap().asked_by, None, "a stand-in");
        read.status = SessionStatus::Idle;
        doc.upsert_session(&read).unwrap();
        assert!(doc.held_fields("sessions", "c1").is_empty());
        doc.set_sealer(sealer);
        let session = doc.read_sessions().unwrap().remove(0);
        assert_eq!(session.status, SessionStatus::Idle);
        let asking = session.asking.unwrap();
        assert_eq!(asking.asked_by.as_deref(), Some("SECRET-ASKER"));
    }

    #[test]
    fn a_value_that_is_its_own_stand_in_is_not_held() {
        // What a read without the key gives (a title's placeholder): held
        // and written later, it would replace the real title.
        let (mut doc, sealer) = restarted_without_sealer();
        doc.rename_chat("c1", cypher_e2e::fields::CHAT_TITLE)
            .unwrap();
        assert!(doc.held_fields("chats", "c1").is_empty());
        doc.rename_chat("c1", "A real title").unwrap();
        assert_eq!(doc.held_fields("chats", "c1"), vec!["title"]);
        doc.set_sealer(sealer);
        assert_eq!(
            doc.chat("c1").unwrap().unwrap().title.as_deref(),
            Some("A real title")
        );
    }

    #[test]
    fn a_shipped_clients_rename_shows_and_is_sealed_again() {
        let (ak, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer);
        encrypted_chat(&mut doc, &ak, "c1");
        doc.rename_chat("c1", "Sealed title").unwrap();
        doc.settle_pending_locally();
        // 0.4.10 writes the plain field, newer than the sealed one.
        let mut raw = doc.raw_row("chats", "c1").unwrap();
        raw.fields
            .insert("title".into(), serde_json::json!("Renamed on 0.4.10"));
        std::thread::sleep(std::time::Duration::from_millis(3));
        raw.clocks
            .insert("title".into(), hlc_by(Utc::now().timestamp_millis(), "old"));
        doc.apply_rows(2, vec![raw]);
        std::thread::sleep(std::time::Duration::from_millis(3));
        assert_eq!(
            doc.chat("c1").unwrap().unwrap().title.as_deref(),
            Some("Renamed on 0.4.10")
        );
        assert_eq!(doc.reseal_due(), 1);
        let raw = doc.raw_row("chats", "c1").unwrap();
        assert_eq!(raw.fields["title"], cypher_e2e::fields::CHAT_TITLE);
        assert_eq!(
            doc.chat("c1").unwrap().unwrap().title.as_deref(),
            Some("Renamed on 0.4.10")
        );
        assert_eq!(doc.reseal_due(), 0);
    }

    #[test]
    fn bot_work_sealed_row_units_matches_real_sealer_and_always_passes_registry_caps() {
        let (ak, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer);
        doc.put_record(
            "bots",
            "b1",
            serde_json::from_value(json!({"id": "b1"})).unwrap(),
        )
        .unwrap();
        let (e2e, key) = RowE2e::mint(&ak, "bots", "b1", RowState::On, Some(1));
        doc.set_row_e2e("bots", "b1", &e2e).unwrap();

        let make_work = |id: &str, detail: String, instruction: String, result: Option<String>| {
            cypher_proto::BotWork {
                steered: vec!["s-1".into(), "s-2".into()],
                id: id.into(),
                bot_id: "b1".into(),
                kind: cypher_proto::WorkKind::Delegate,
                context_entry_id: Some("entry-1".into()),
                worktree: Some(true),
                title: "更新示例文档与验证🚀".into(),
                instruction,
                summary: Some("摘要：\"引号\"\\\n与控制字符\u{0007}".into()),
                steps: vec![cypher_proto::WorkStep {
                    id: "1".into(),
                    title: "步骤一".into(),
                    project: Some("sp-1".into()),
                    detail: Some(detail),
                    state: cypher_proto::StepState::Done,
                    sessions: vec!["00000000-0000-0000-0000-000000000099".into()],
                    note: Some("进度说明".into()),
                    started_at: Some(1_798_700_000_000),
                    ended_at: Some(1_798_701_000_000),
                    session_choice: cypher_proto::SessionChoice {
                        model: Some("mock/model-1".into()),
                        thinking: Some(cypher_proto::ReasoningLevel::XHigh),
                        fast: Some(true),
                    },
                }],
                state: cypher_proto::WorkState::Done,
                chat_id: "topic-1".into(),
                tool_call_id: Some("tc-1".into()),
                thread_chat_id: Some("thread-1".into()),
                created_at: 1_798_700_000_000,
                started_at: Some(1_798_700_000_000),
                ended_at: Some(1_798_701_000_000),
                result,
                decision: Some(cypher_proto::PlanDecision {
                    approve: true,
                    at: 1_798_700_000_000,
                }),
                stop_requested_at: None,
                notify: true,
                time_limit_minutes: Some(60),
                time_added_minutes: Some(30),
                warned_at: Some(1_798_700_500_000),
                coordinator_choice: Default::default(),
                body_rev: Some("0123456789abcdef".into()),
                result_rev: Some("fedcba9876543210".into()),
                level: Some(SandboxLevel::WorkspaceWrite),
                proposed_level: Some(SandboxLevel::WorkspaceWrite),
                applied_level: Some(SandboxLevel::WorkspaceWrite),
                level_quote: Some("请直接改代码并跑测试".into()),
                last_seen_at: Some(1_798_701_000_000),
            }
        };

        let cases = [
            // Legacy stuck-row shape: 4,000 CJK detail + 2,000 CJK result.
            make_work(
                "w-cjk",
                "官".repeat(4_000),
                "指".repeat(1_000),
                Some("结".repeat(2_000)),
            ),
            // Mixed emoji, CJK, quotes, newlines and control escapes.
            make_work(
                "w-mixed",
                "你🚀\"\n\u{0001}".repeat(800),
                "指\\\"\t🚀".repeat(400),
                Some("果🚀\r\n".repeat(500)),
            ),
            // Short ASCII row with no result.
            make_work("w-short", "short detail".into(), "short".into(), None),
        ];

        for mut work in cases {
            work.clamp();
            let Value::Object(map) = serde_json::to_value(&work).unwrap() else {
                panic!("object");
            };
            let sealed: BTreeMap<String, Value> =
                cypher_e2e::fields::seal_fields(cypher_proto::KIND_BOT_WORK, &work.id, &map, &key)
                    .into_iter()
                    .collect();
            let actual_units = serde_json::to_string(&sealed)
                .unwrap()
                .encode_utf16()
                .count()
                + cypher_proto::KIND_BOT_WORK.len()
                + work.id.len();
            assert_eq!(
                work.sealed_row_units(),
                actual_units,
                "{}: sealed_row_units must match seal_fields + check_record exactly",
                work.id
            );
            assert!(actual_units <= cypher_proto::WORK_ROW_MAX);
            assert!(actual_units <= RECORD_MAX_BYTES);

            doc.put_record(cypher_proto::KIND_BOT_WORK, &work.id, map)
                .expect("clamped BotWork must pass put_record under E2E");
        }
        let pushable = doc.take_pushable();
        assert!(!pushable.is_empty());
        for batch in &pushable {
            for op in &batch.ops {
                assert!(
                    op_units(op) <= EDGE_OP_MAX_UNITS,
                    "op {} {} exceeded EDGE_OP_MAX_UNITS: {}",
                    op.kind,
                    op.id,
                    op_units(op)
                );
            }
        }
    }

    #[test]
    fn reseal_row_and_write_held_split_oversized_multi_field_writes_and_fit_legacy_work() {
        let (ak, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer.clone());

        // Plaintext workspace with:
        // 1) a routine whose combined sealed fields exceed RECORD_MAX_BYTES
        //    (3,000 CJK prompt ~12,067 + 1,500 CJK runNote ~6,080 + 800 CJK lastRun ~3,300),
        //    though each individual field fits <= RECORD_MAX_BYTES.
        // 2) a legacy oversized plaintext botWork row (4,000 CJK detail ~16,100 > EDGE_OP_MAX_UNITS).
        doc.put_record(
            "bots",
            "w1",
            serde_json::from_value(json!({"id": "w1", "name": "Ops"})).unwrap(),
        )
        .unwrap();
        let routine_prompt = "巡".repeat(3_000);
        let routine_note = "注".repeat(1_500);
        let routine_summary = "结".repeat(800);
        doc.put_record(
            cypher_proto::KIND_BOT_ROUTINES,
            "r1",
            serde_json::from_value(json!({
                "id": "r1",
                "botId": "w1",
                "name": "每日巡检",
                "prompt": routine_prompt,
                "runNote": { "at": 10, "text": routine_note },
                "lastRun": { "at": 10, "endedAt": 20, "outcome": "done", "summary": routine_summary },
                "createdAt": 1,
                "updatedAt": 2
            }))
            .unwrap(),
        )
        .unwrap();
        let legacy_work = json!({
            "id": "wk-legacy",
            "botId": "w1",
            "title": "旧任务",
            "instruction": "旧指令",
            "steps": [{ "id": "1", "title": "步", "detail": "详".repeat(4_000), "state": "done" }],
            "state": "done",
            "chatId": "c1",
            "createdAt": 1,
            "result": "果".repeat(2_000),
        });
        doc.put_record(
            cypher_proto::KIND_BOT_WORK,
            "wk-legacy",
            serde_json::from_value(legacy_work).unwrap(),
        )
        .unwrap();
        doc.settle_pending_locally();

        // Convert the workspace to E2E: switch_row_on calls reseal_row on r1 and wk-legacy.
        let (converting, _) = RowE2e::mint(&ak, "bots", "w1", RowState::Converting, None);
        doc.set_row_e2e("bots", "w1", &converting).unwrap();
        assert!(doc.switch_row_on("bots", "w1", 99).unwrap());

        // Every pending batch must be pushable (zero held-back oversized ops).
        let pending_before = doc.pending_len();
        let pushed = doc.take_pushable();
        assert_eq!(
            pushed.len(),
            pending_before,
            "no reseal batch may be held back as unpushable"
        );
        for batch in &pushed {
            for op in &batch.ops {
                assert!(
                    op_units(op) <= EDGE_OP_MAX_UNITS,
                    "{} {} op {} > {}",
                    op.kind,
                    op.id,
                    op_units(op),
                    EDGE_OP_MAX_UNITS
                );
            }
        }
        // Routine r1 kept ALL three fields intact by splitting into multiple ops.
        let r1 = doc.record(cypher_proto::KIND_BOT_ROUTINES, "r1").unwrap();
        assert_eq!(r1["prompt"], routine_prompt);
        assert_eq!(r1["runNote"]["text"], routine_note);
        assert_eq!(r1["lastRun"]["summary"], routine_summary);
        let r1_wire =
            serde_json::to_string(&doc.raw_row(cypher_proto::KIND_BOT_ROUTINES, "r1").unwrap())
                .unwrap();
        assert!(!r1_wire.contains("巡") && !r1_wire.contains("注") && !r1_wire.contains("结"));

        // Legacy botWork wk-legacy was clamped and sealed cleanly (no plaintext left).
        let wk_wire = serde_json::to_string(
            &doc.raw_row(cypher_proto::KIND_BOT_WORK, "wk-legacy")
                .unwrap(),
        )
        .unwrap();
        assert!(!wk_wire.contains("详") && !wk_wire.contains("果"));
        let wk_decoded: cypher_proto::BotWork = serde_json::from_value(
            doc.record(cypher_proto::KIND_BOT_WORK, "wk-legacy")
                .unwrap(),
        )
        .unwrap();
        assert!(wk_decoded.sealed_row_units() <= cypher_proto::WORK_ROW_MAX);

        // Also verify `write_held` splits multi-field held writes cleanly once a key arrives.
        let mut no_key = RegistryDoc::new("dev-b");
        copy_rows(&doc, &["bots"], &mut no_key);
        no_key
            .put_record(
                cypher_proto::KIND_BOT_ROUTINES,
                "r2",
                serde_json::from_value(json!({
                    "id": "r2",
                    "botId": "w1",
                    "name": "新巡检",
                    "prompt": "新".repeat(3_000),
                    "runNote": { "at": 20, "text": "备".repeat(1_500) },
                    "createdAt": 1,
                    "updatedAt": 2,
                }))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            no_key.held_fields(cypher_proto::KIND_BOT_ROUTINES, "r2"),
            vec!["name", "prompt", "runNote"]
        );
        no_key.set_sealer(sealer);
        assert!(
            no_key
                .held_fields(cypher_proto::KIND_BOT_ROUTINES, "r2")
                .is_empty()
        );
        let held_pushed = no_key.take_pushable();
        assert!(!held_pushed.is_empty());
        for batch in &held_pushed {
            for op in &batch.ops {
                assert!(op_units(op) <= EDGE_OP_MAX_UNITS);
            }
        }
        let r2_after = no_key
            .record(cypher_proto::KIND_BOT_ROUTINES, "r2")
            .unwrap();
        assert_eq!(r2_after["name"], "新巡检");
        assert_eq!(r2_after["prompt"], "新".repeat(3_000));
        assert_eq!(r2_after["runNote"]["text"], "备".repeat(1_500));
    }

    #[test]
    fn reseal_row_skips_impossible_single_field_without_wedging_other_fields() {
        let (ak, sealer) = ring();
        let mut doc = RegistryDoc::new("dev-a");
        doc.set_sealer(sealer);
        doc.put_record(
            "bots",
            "w1",
            serde_json::from_value(json!({"id": "w1"})).unwrap(),
        )
        .unwrap();
        // A legacy plaintext botExchanges row with an 8,000-CJK review field
        // (~32,000 sealed units, impossible in one 16 KiB op) plus a normal question.
        doc.put_record(
            cypher_proto::KIND_BOT_EXCHANGES,
            "ex1",
            serde_json::from_value(json!({
                "id": "ex1",
                "botId": "w1",
                "connectionId": "c1",
                "direction": "incoming",
                "question": "简单问题",
                "askedAt": 1,
                "review": { "send": true, "at": 2, "text": "审".repeat(8_000) }
            }))
            .unwrap(),
        )
        .unwrap();
        doc.settle_pending_locally();

        let (converting, _) = RowE2e::mint(&ak, "bots", "w1", RowState::Converting, None);
        doc.set_row_e2e("bots", "w1", &converting).unwrap();
        assert!(doc.switch_row_on("bots", "w1", 99).unwrap());

        let pending_before = doc.pending_len();
        let pushed = doc.take_pushable();
        assert_eq!(
            pushed.len(),
            pending_before,
            "impossible single field must be skipped rather than enqueueing an unpushable batch"
        );
        // The fitting `question` field was still sealed and pushed (`StandIn::Omit`
        // deletes the plain field via `Value::Null` and writes `questionSealed`).
        let raw = doc
            .raw_row(cypher_proto::KIND_BOT_EXCHANGES, "ex1")
            .unwrap();
        assert!(raw.fields.contains_key("questionSealed"));
        assert!(!raw.fields.contains_key("question"));
        assert_eq!(
            doc.record(cypher_proto::KIND_BOT_EXCHANGES, "ex1").unwrap()["question"],
            "简单问题"
        );
    }
}

/// `protocol/vectors/sealed-writes-v1.json`: a write to an encrypted row by
/// a device without its write key. The phone runs the same file
/// (`CypherTests/Sync/SealedWritesVectorTests.swift`).
#[test]
fn shared_vectors_sealed_writes_without_a_key() {
    let v: Value = serde_json::from_str(include_str!(
        "../../../../protocol/vectors/sealed-writes-v1.json"
    ))
    .unwrap();
    let cases = v["cases"].as_array().unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let kind = case["kind"].as_str().unwrap();
        let set: BTreeMap<String, Value> = serde_json::from_value(case["set"].clone()).unwrap();
        let (key_kind, key_id) = sealing::key_target(kind, "row-1", &set).expect(name);
        let e2e: cypher_e2e::RowE2e =
            serde_json::from_value(json!({ "v": 1, "state": case["rowState"], "keys": [] }))
                .expect(name);
        let key_row = sealing::KeyRow {
            kind: key_kind,
            id: key_id,
            e2e,
        };
        let out = sealing::seal_set(kind, "row-1", set.clone(), Some(&key_row), None);
        let write: BTreeMap<String, Value> = serde_json::from_value(case["write"].clone()).unwrap();
        assert_eq!(out.set, write, "{name}: written now");
        let held: Vec<String> = serde_json::from_value(case["held"].clone()).unwrap();
        assert_eq!(
            out.held.keys().cloned().collect::<Vec<_>>(),
            held,
            "{name}: held"
        );
        let dropped: Vec<String> = serde_json::from_value(case["dropped"].clone()).unwrap();
        let left_out: Vec<String> = set
            .keys()
            .filter(|f| !out.set.contains_key(*f) && !out.held.contains_key(*f))
            .cloned()
            .collect();
        assert_eq!(left_out, dropped, "{name}: left out");
    }
}

#[test]
fn chat_config_computer_use_round_trips_through_registry_and_snapshot() {
    let mut doc = RegistryDoc::new("dev-a");
    let mut c = chat("c-cu", "dev-a");
    c.config = Some(ChatConfig {
        harness: HarnessId::ClaudeCode,
        model: Some("claude-opus-5".into()),
        reasoning: Some(cypher_proto::ReasoningLevel::High),
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        computer_use: Some(cypher_proto::ChatComputerUseConfig::dedicated(
            Some(HarnessId::Pi),
            "openai-codex/gpt-6.1-terra",
            Some(cypher_proto::ReasoningLevel::Low),
        )),
    });
    doc.upsert_chat(&c).unwrap();

    // Round-trip through snapshot export/import preserves computerUse verbatim.
    let bytes = doc.to_bytes().unwrap();
    let loaded = RegistryDoc::from_bytes(&bytes, "dev-a").unwrap();
    let read = loaded.chat("c-cu").unwrap().unwrap();
    assert_eq!(read.config, c.config);

    // Updating config via set_chat_config transitions cleanly to disabled and follow-chat.
    let mut updated = loaded;
    let disabled_cfg = ChatConfig {
        computer_use: Some(cypher_proto::ChatComputerUseConfig::disabled()),
        ..c.config.clone().unwrap()
    };
    assert!(updated.set_chat_config("c-cu", &disabled_cfg).unwrap());
    assert_eq!(
        updated.chat("c-cu").unwrap().unwrap().config,
        Some(disabled_cfg)
    );

    let follow_cfg = ChatConfig {
        computer_use: None,
        ..c.config.unwrap()
    };
    assert!(updated.set_chat_config("c-cu", &follow_cfg).unwrap());
    assert_eq!(
        updated.chat("c-cu").unwrap().unwrap().config,
        Some(follow_cfg)
    );
}
