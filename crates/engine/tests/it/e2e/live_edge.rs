//! The canary session (docs/design/e2e-chats.md §14.3) against a real Edge:
//! two engines of one user, through the canary Worker on `wrangler dev`
//! (`apps/edge`: `npm run dev:canary`, AUTH_MODE=dev, E2E_NEW_CHATS=manual).
//! Every piece of content of an encrypted chat and workspace carries a
//! canary; afterwards `apps/edge/scripts/canary-scan.mjs` dumps every
//! Durable Object and R2 object and must find none of them.
//!
//! ```sh
//! CYPHER_E2E_LIVE_EDGE=http://127.0.0.1:27650 \
//!   cargo test -p cypher-engine --test it e2e::live_edge -- --ignored --nocapture
//! # then, in apps/edge:
//! node scripts/canary-scan.mjs --url http://127.0.0.1:27650 <the canaries it printed>
//! ```
//!
//! Memory writes are not in the script: memory stores are encrypted with
//! conversion (§9.5, step 5).

use crate::support;

use std::sync::Arc;

use cypher_e2e::recovery::KdfParams;
use cypher_engine::device_trust::{DeviceTrust, HttpEdge, TrustEdge};
use cypher_engine::e2e::{ConvertOptions, E2e, E2eEdge, HttpE2eEdge, Keyring};
use cypher_engine::{EdgeConfig, EngineCore, HarnessRegistry, RecordFields};
use cypher_proto::HarnessId;
use cypher_trust::{DeviceKeys, TrustChain};

use support::wait_for;

/// The canaries, one per kind of content, unique per run.
fn canaries(run: &str) -> Vec<(String, String)> {
    [
        "TITLE",
        "MESSAGE",
        "REPLY",
        "CHILD-TASK",
        "WORKSPACE-NAME",
        "WORKSPACE-INSTRUCTIONS",
        "PLAN-TITLE",
        "PLAN-INSTRUCTION",
        "TOPIC-SUMMARY",
        "DECISION",
    ]
    .iter()
    .map(|kind| (kind.to_string(), format!("CANARY-{kind}-{run}")))
    .collect()
}

struct Live {
    core: EngineCore,
    keyring: Keyring,
    _dir: tempfile::TempDir,
}

async fn live_device(url: &str, org: &str, user: &str, keys: &DeviceKeys) -> Live {
    live_device_with(url, org, user, keys, Default::default()).await
}

async fn live_device_with(
    url: &str,
    org: &str,
    user: &str,
    keys: &DeviceKeys,
    convert: ConvertOptions,
) -> Live {
    let id = keys.device_id.clone();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("device-id"), &id).unwrap();
    cypher_secrets::Secret::new(data.join("device-keys.json"))
        .write(&keys.to_bytes())
        .unwrap();
    let bearer = format!("{user}@{org}");
    let config = EdgeConfig::with_static_token(url, bearer.clone());
    let core = support::test_engine(|| {
        EngineCore::assemble_with_identity(
            &data,
            Arc::new(HarnessRegistry::new()),
            HarnessId::Mock,
            Some(config),
            org,
            user,
        )
    });
    let token: Arc<dyn cypher_rpc::TokenSource> = Arc::new(cypher_rpc::StaticToken(bearer));
    let trust = DeviceTrust::open(
        &data,
        user,
        &id,
        &id,
        Arc::new(HttpEdge::new(url, token.clone())),
    )
    .unwrap();
    trust.sync().await.expect("chain sync");
    core.set_trust(trust.clone());
    let edge: Arc<dyn E2eEdge> = Arc::new(HttpE2eEdge::new(url, token));
    let keyring = Keyring::open(&data, user, Arc::new(trust), edge.clone()).unwrap();
    keyring.set_kdf_for_tests(KdfParams {
        m: 19_456,
        t: 1,
        ..KdfParams::with_salt([0; 16])
    });
    core.set_e2e(E2e {
        keyring: keyring.clone(),
        edge,
        convert,
    });
    wait_for(|| core.workspace.registry_synced(), "registry joined").await;
    Live {
        core,
        keyring,
        _dir: dir,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the canary Edge: set CYPHER_E2E_LIVE_EDGE (npm run dev:canary in apps/edge)"]
async fn a_canary_session_leaves_no_plaintext_on_a_real_edge() {
    let url = cypher_env::var("E2E_LIVE_EDGE").expect("set CYPHER_E2E_LIVE_EDGE");
    let run = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let org = format!("org-{run}");
    let user = format!("user-{run}");
    let canary: std::collections::HashMap<String, String> = canaries(&run).into_iter().collect();
    // Rooms are claimed by their first user: every run names its own.
    let enc = format!("c-enc-{run}");
    let plain = format!("c-plain-{run}");

    // The device group: A founds it and adds B, appended to the real
    // TrustRoom (it validates every entry).
    let keys_a = DeviceKeys::generate(format!("dev-a-{run}"));
    let keys_b = DeviceKeys::generate(format!("dev-b-{run}"));
    let mut chain = TrustChain::genesis(&keys_a, "A", 1).unwrap();
    let add = chain.propose_add(&keys_a, keys_b.public("B"), 2).unwrap();
    chain.append(add).unwrap();
    let token: Arc<dyn cypher_rpc::TokenSource> =
        Arc::new(cypher_rpc::StaticToken(format!("{user}@{org}")));
    let trust_edge = HttpEdge::new(&url, token);
    for entry in chain.entries() {
        let appended = trust_edge.append(entry).await.expect("append");
        assert_eq!(appended, cypher_engine::device_trust::Append::Done);
    }

    let a = live_device(&url, &org, &user, &keys_a).await;
    let b = live_device(&url, &org, &user, &keys_b).await;
    a.keyring
        .set_up("correct horse battery staple")
        .await
        .expect("set up on the real TrustRoom");
    b.keyring.sync().await.unwrap();
    assert!(b.keyring.holds_key(), "B opened its envelope");
    a.keyring.set_new_chats(true).await.expect("policy");
    let dir = tempfile::tempdir().unwrap();
    a.core
        .workspace
        .create_space(
            "sp",
            &keys_a.device_id,
            dir.path().to_str().unwrap(),
            None,
            false,
        )
        .unwrap();

    // An encrypted chat: title, messages from both devices, a child.
    a.core
        .workspace
        .create_chat(&enc, Some("sp"), None, None, None)
        .unwrap();
    assert!(a.core.workspace.chat_encrypted(&enc));
    a.core
        .workspace
        .rename_chat(&enc, &canary["TITLE"])
        .unwrap();
    a.core
        .doc_host
        .open(&enc)
        .unwrap()
        .write_user_message("m1", &canary["MESSAGE"], 1_000)
        .unwrap();
    wait_for(
        || {
            b.core
                .workspace
                .chat(&enc)
                .ok()
                .flatten()
                .and_then(|c| c.title)
                .as_deref()
                == Some(canary["TITLE"].as_str())
        },
        "B sees the title",
    )
    .await;
    b.core.doc_host.open(&enc).unwrap();
    wait_for(
        || {
            serde_json::to_string(&support::entries(&b.core, &enc))
                .unwrap()
                .contains(&canary["MESSAGE"])
        },
        "B reads the message through e2e1",
    )
    .await;
    b.core
        .doc_host
        .open(&enc)
        .unwrap()
        .write_user_message("m2", &canary["REPLY"], 2_000)
        .unwrap();
    wait_for(
        || {
            serde_json::to_string(&support::entries(&a.core, &enc))
                .unwrap()
                .contains(&canary["REPLY"])
        },
        "A reads B's reply",
    )
    .await;
    let root = a.core.workspace.chat(&enc).unwrap().unwrap();
    a.core
        .workspace
        .create_child_chat(
            &root,
            "run-1",
            "scout",
            &canary["CHILD-TASK"],
            cypher_proto::SubagentRunMode::Sync,
            None,
            cypher_proto::ChildAgentProfile {
                read_only: false,
                system_prompt: "be brief".into(),
                tools: vec![],
                model: None,
                thinking: None,
            },
            "Scout",
            None,
        )
        .unwrap();

    // An encrypted workspace with a plan, a topic summary and a decision.
    let client = cypher_rpc::memory_client(a.core.rpc_service());
    let bot: cypher_proto::Bot = serde_json::from_value(
        client
            .call(
                cypher_rpc::methods::CREATE_BOT,
                serde_json::json!({
                    "targetDeviceId": a.core.device_id,
                    "name": canary["WORKSPACE-NAME"],
                    "instructions": canary["WORKSPACE-INSTRUCTIONS"],
                }),
            )
            .await
            .expect("CreateBot"),
    )
    .unwrap();
    assert!(
        a.core.workspace.row_e2e("bots", &bot.id).is_some(),
        "the workspace is encrypted"
    );
    let records = [
        (
            cypher_proto::KIND_BOT_WORK,
            "work-1",
            serde_json::json!({"id": "work-1", "botId": bot.id, "title": canary["PLAN-TITLE"],
                "instruction": canary["PLAN-INSTRUCTION"], "chatId": bot.chat_id,
                "createdAt": 1, "state": "planning"}),
        ),
        (
            cypher_proto::KIND_BOT_SEGMENTS,
            "seg-1",
            serde_json::json!({"id": "seg-1", "botId": bot.id, "chatId": bot.chat_id, "seq": 1,
                "summary": canary["TOPIC-SUMMARY"], "title": canary["TOPIC-SUMMARY"]}),
        ),
        (
            cypher_proto::KIND_BOT_DECISIONS,
            "dec-1",
            serde_json::json!({"id": "dec-1", "botId": bot.id, "chatId": bot.chat_id,
                "text": canary["DECISION"], "at": 1}),
        ),
    ];
    for (kind, id, value) in records {
        a.core
            .workspace
            .put_record(kind, id, &value, RecordFields::All)
            .expect("record");
    }

    // The control: a plaintext chat beside it, whose canary the scan must
    // find (so a clean scan means something).
    let control = format!("CONTROL-PLAIN-{run}");
    a.core
        .workspace
        .create_chat_encrypted(&plain, Some("sp"), None, None, None, Some(false))
        .unwrap();
    a.core
        .doc_host
        .open(&plain)
        .unwrap()
        .write_user_message("m1", &control, 1_000)
        .unwrap();

    // Let everything reach the Edge: registry pushes and checkpoints.
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    a.core.doc_host.flush_all();
    b.core.doc_host.flush_all();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;

    let mut list: Vec<&String> = canary.values().collect();
    list.sort();
    println!(
        "CANARIES {}",
        list.iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!("CONTROL {control}");
    println!("USER {user} ORG {org}");
}

/// Conversion (§9) against the real Edge: a plaintext chat with canaries,
/// a shipped client's straggler pushed into `chat2` during the drain, then
/// the stub. Afterwards the scan must find none of the canaries (and the
/// printed control, written into a chat left plaintext).
///
/// ```sh
/// CYPHER_E2E_LIVE_EDGE=http://127.0.0.1:27650 \
///   cargo test -p cypher-engine --test it e2e::live_edge::a_converted -- --ignored --nocapture
/// ```
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the canary Edge: set CYPHER_E2E_LIVE_EDGE (npm run dev:canary in apps/edge)"]
async fn a_converted_chat_leaves_no_plaintext_on_a_real_edge() {
    let url = cypher_env::var("E2E_LIVE_EDGE").expect("set CYPHER_E2E_LIVE_EDGE");
    let run = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    let org = format!("org-{run}");
    let user = format!("user-{run}");
    let chat = format!("c-conv-{run}");
    let plain = format!("c-plain-{run}");
    let canaries = [
        format!("CONV-TITLE-{run}"),
        format!("CONV-MESSAGE-{run}"),
        format!("CONV-STRAGGLER-{run}"),
    ];
    let keys_a = DeviceKeys::generate(format!("dev-a-{run}"));
    let chain = TrustChain::genesis(&keys_a, "A", 1).unwrap();
    let bearer = format!("{user}@{org}");
    let token: Arc<dyn cypher_rpc::TokenSource> = Arc::new(cypher_rpc::StaticToken(bearer.clone()));
    let trust_edge = HttpEdge::new(&url, token);
    for entry in chain.entries() {
        trust_edge.append(entry).await.expect("append");
    }
    let fast = ConvertOptions {
        drain_min: std::time::Duration::from_secs(3),
        drain_quiet: std::time::Duration::from_secs(3),
        poll: std::time::Duration::from_millis(500),
        ..Default::default()
    };
    let a = live_device_with(&url, &org, &user, &keys_a, fast).await;
    a.keyring
        .set_up("correct horse battery staple")
        .await
        .expect("set up on the real TrustRoom");
    let dir = tempfile::tempdir().unwrap();
    a.core
        .workspace
        .create_space(
            "sp",
            &keys_a.device_id,
            dir.path().to_str().unwrap(),
            None,
            false,
        )
        .unwrap();
    for (id, title, body) in [
        (&chat, &canaries[0], &canaries[1]),
        (
            &plain,
            &format!("CONTROL-TITLE-{run}"),
            &format!("CONTROL-PLAIN-{run}"),
        ),
    ] {
        a.core
            .workspace
            .create_chat_encrypted(id, Some("sp"), None, None, None, Some(false))
            .unwrap();
        a.core.workspace.rename_chat(id, title).unwrap();
        a.core
            .doc_host
            .open(id)
            .unwrap()
            .write_user_message("m1", body, 1_000)
            .unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    a.core
        .workspace
        .set_chat_encrypt_requested(&chat, Some(1))
        .unwrap();
    wait_for(|| a.core.workspace.chat_encrypted(&chat), "switched").await;
    // A shipped client that hadn't seen the switch: a plaintext row in chat2.
    let base = a
        .core
        .doc_host
        .open(&chat)
        .unwrap()
        .doc()
        .export_snapshot()
        .unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&base).unwrap();
    doc.set_peer_id(0x0123_4567).unwrap();
    let before = doc.oplog_vv();
    doc.get_map("straggler")
        .insert("text", canaries[2].as_str())
        .unwrap();
    doc.commit();
    let row = doc.export(loro::ExportMode::updates(&before)).unwrap();
    let status = reqwest::Client::new()
        .post(format!("{url}/chat2/{chat}/rows"))
        .query(&[("batchId", "old-1"), ("device", "old-phone")])
        .bearer_auth(&bearer)
        .body(row)
        .send()
        .await
        .unwrap()
        .status();
    assert!(status.is_success(), "{status}");
    support::wait_for_within(
        || {
            a.core
                .doc_host
                .converter()
                .is_some_and(|c| c.rows().is_empty())
        },
        "the conversion finished",
        std::time::Duration::from_secs(120),
    )
    .await;
    assert!(
        a.core
            .doc_host
            .open(&chat)
            .unwrap()
            .doc()
            .doc()
            .get_map("straggler")
            .get("text")
            .is_some(),
        "the straggler reached the host"
    );
    // A shipped client pushing now is refused.
    let refused = reqwest::Client::new()
        .post(format!("{url}/chat2/{chat}/rows"))
        .query(&[("batchId", "old-2"), ("device", "old-phone")])
        .bearer_auth(&bearer)
        .body(b"plain".to_vec())
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(refused.as_u16(), 409);
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    println!("CANARIES {}", canaries.join(" "));
    println!("CONTROL CONTROL-PLAIN-{run}");
    println!("USER {user} ORG {org}");
}
