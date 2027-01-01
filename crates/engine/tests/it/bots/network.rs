//! The bot network (docs/design/agent-bots.md §11) between two engines,
//! each signed in as its own user, through an in-process fake Edge
//! (`support/bot_edge.rs`): invites and connections on both sides, peer
//! questions in Auto, Review and Off, revocation, late answers, the taint
//! rule, and the local profile with no network.

use crate::support;
use crate::support::bot_edge;

use std::sync::{Arc, Mutex};

use cypher_doc::MessageRole;
use cypher_engine::EngineCore;
use cypher_engine::HarnessRegistry;
use cypher_proto::{
    ActivityKind, Bot, BotConnection, BotExchange, BotOrigin, BotScope, BotThread, ChatConfig,
    ExchangeDirection, ExchangeState, HarnessId, ProjectGrant, ReasoningLevel, RunRequest,
    SWITCH_RUNTIME_OPTION, SandboxLevel, SessionStatus,
};

use bot_edge::FakeHub;
use support::{wait_for, wait_for_within};

type Runs = Arc<Mutex<Vec<(RunRequest, Option<cypher_harness::BotRunEnv>)>>>;

/// One user's engine with one bot.
struct Side {
    core: EngineCore,
    bot: Bot,
    runs: Runs,
    /// The signed-in owner peers see; tests change their photo.
    owner: Arc<Mutex<cypher_engine::bots::Owner>>,
    _dir: tempfile::TempDir,
}

/// What every peer question is answered with (secrets included, to see the
/// scrub at work).
const PEER_REPLY: &str = "Billing is green: invoices v2 shipped. Deploy key AKIAIOSFODNN7EXAMPLE.";

/// A stand-in Pi: peer questions get [`PEER_REPLY`], anything else "Noted.".
fn harness(runs: Runs) -> support::TestHarness {
    support::TestHarness::new(HarnessId::Pi, "Bot", move |request, controls| {
        runs.lock()
            .unwrap()
            .push((request.clone(), controls.host.profile.bot().cloned()));
        let text = if request.prompt.starts_with("Question from") {
            PEER_REPLY
        } else {
            "Noted."
        };
        support::reply(HarnessId::Pi, &request, "sess", text)
    })
}

async fn side(hub: &Arc<FakeHub>, user: &str, owner: &str, bot_name: &str) -> Side {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let (core, runs, owner) = engine(hub, &dir, user, owner);
    let client = cypher_rpc::memory_client(core.rpc_service());
    let bot: Bot = serde_json::from_value(
        client
            .call(
                cypher_rpc::methods::CREATE_BOT,
                serde_json::json!({
                    "targetDeviceId": core.device_id,
                    "name": bot_name,
                    "scope": BotScope { projects: ProjectGrant::All, ..Default::default() },
                }),
            )
            .await
            .expect("CreateBot"),
    )
    .unwrap();
    Side {
        core,
        bot,
        runs,
        owner,
        _dir: dir,
    }
}

/// `side`'s engine stopped and started again on the same data.
async fn restart(hub: &Arc<FakeHub>, side: Side, user: &str, owner: &str) -> Side {
    let Side {
        core, bot, _dir, ..
    } = side;
    core.shutdown().await;
    drop(core);
    let (core, runs, owner) = engine(hub, &_dir, user, owner);
    Side {
        core,
        bot,
        runs,
        owner,
        _dir,
    }
}

/// One user's engine on `dir`, signed in to `hub`, its spaces made.
fn engine(
    hub: &Arc<FakeHub>,
    dir: &tempfile::TempDir,
    user: &str,
    owner: &str,
) -> (EngineCore, Runs, Arc<Mutex<cypher_engine::bots::Owner>>) {
    let data = dir.path().join("data");
    let device = format!("dev-{user}");
    std::fs::write(data.join("device-id"), &device).unwrap();
    let runs = Runs::default();
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(harness(runs.clone())));
    let core = support::test_engine(|| {
        EngineCore::assemble(&data, Arc::new(registry), HarnessId::Pi, None)
    });
    // A project the bot reads, and one the connection will hide.
    for space in ["sp-billing", "sp-secret"] {
        let path = dir.path().join(space);
        if path.exists() {
            continue; // a restart: the spaces are there
        }
        std::fs::create_dir_all(&path).unwrap();
        core.workspace
            .create_space(space, &core.device_id, path.to_str().unwrap(), None, false)
            .unwrap();
    }
    let owner = Arc::new(Mutex::new(cypher_engine::bots::Owner {
        name: owner.to_string(),
        avatar_url: None,
    }));
    let profile = owner.clone();
    core.bots
        .set_owner(Arc::new(move || Some(profile.lock().unwrap().clone())));
    core.bots.attach_network(hub.client(user));
    hub.register_device(&device, user, core.bots.clone());
    (core, runs, owner)
}

async fn call(core: &EngineCore, method: &str, params: serde_json::Value) -> serde_json::Value {
    cypher_rpc::memory_client(core.rpc_service())
        .call(method, params)
        .await
        .unwrap_or_else(|err| panic!("{method}: {err}"))
}

/// One bot tool call as the bot tools extension makes it: with the Pi tool
/// call's id, which the RPC hands the tool beside the model's arguments.
async fn tool(core: &EngineCore, chat_id: &str, name: &str, args: serde_json::Value) -> String {
    let reply = call(
        core,
        cypher_rpc::methods::BOT_TOOL,
        serde_json::json!({ "chatId": chat_id, "tool": name, "args": args, "toolCallId": "call-1" }),
    )
    .await;
    reply["text"].as_str().expect("text").to_string()
}

async fn mutate(core: &EngineCore, op: serde_json::Value) {
    call(core, cypher_rpc::methods::MUTATE, op).await;
}

fn connections(side: &Side) -> Vec<BotConnection> {
    side.core
        .workspace
        .read_bot_records()
        .connections
        .into_iter()
        .filter(|c| c.bot_id == side.bot.id)
        .collect()
}

fn exchanges(side: &Side, direction: ExchangeDirection) -> Vec<BotExchange> {
    side.core
        .workspace
        .read_bot_records()
        .exchanges
        .into_iter()
        .filter(|e| e.bot_id == side.bot.id && e.direction == direction)
        .collect()
}

/// Whether `side`'s one incoming question has settled as `state`.
fn settled(side: &Side, state: ExchangeState) -> bool {
    exchanges(side, ExchangeDirection::Incoming)
        .first()
        .is_some_and(|e| e.state == state)
}

fn activity(side: &Side, kind: ActivityKind) -> Vec<String> {
    side.core
        .workspace
        .read_bot_records()
        .activity
        .into_iter()
        .filter(|a| a.bot_id == side.bot.id && a.kind == kind)
        .map(|a| a.text)
        .collect()
}

fn peer_questions(side: &Side) -> Vec<(RunRequest, Option<cypher_harness::BotRunEnv>)> {
    side.runs
        .lock()
        .unwrap()
        .iter()
        .filter(|(r, _)| r.prompt.starts_with("Question from"))
        .cloned()
        .collect()
}

/// Alice's "Billing bot" invites; Bob's "Release bot" redeems. Returns the
/// connection id, once both sides hold the row.
async fn connect(alice: &Side, bob: &Side) -> String {
    let invite = call(
        &alice.core,
        cypher_rpc::methods::CREATE_BOT_INVITE,
        serde_json::json!({ "targetDeviceId": alice.core.device_id, "botId": alice.bot.id }),
    )
    .await;
    let code = invite["code"].as_str().expect("code").to_string();
    let connection: BotConnection = serde_json::from_value(
        call(
            &bob.core,
            cypher_rpc::methods::REDEEM_BOT_INVITE,
            serde_json::json!({ "targetDeviceId": bob.core.device_id, "botId": bob.bot.id, "code": code }),
        )
        .await,
    )
    .unwrap();
    wait_for(
        || connections(alice).iter().any(|c| c.id == connection.id),
        "the inviting side learns of the connection",
    )
    .await;
    connection.id
}

async fn pair() -> (Arc<FakeHub>, Side, Side) {
    let hub = FakeHub::new();
    let alice = side(&hub, "alice", "Alice", "Billing bot").await;
    let bob = side(&hub, "bob", "Bob", "Release bot").await;
    (hub, alice, bob)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invite_connects_both_bots_and_auto_answers_flow_back() {
    let (hub, alice, bob) = pair().await;
    let invite = call(
        &alice.core,
        cypher_rpc::methods::CREATE_BOT_INVITE,
        serde_json::json!({ "targetDeviceId": alice.core.device_id, "botId": alice.bot.id }),
    )
    .await;
    let code = invite["code"].as_str().unwrap().to_string();
    let invites = alice.core.workspace.read_bot_records().invites;
    assert_eq!(invites.len(), 1);
    assert_eq!(invites[0].id, invite["inviteId"].as_str().unwrap());
    assert!(
        !serde_json::to_string(&invites[0]).unwrap().contains(&code),
        "the code is never stored"
    );
    let room = code.split('.').next().unwrap().to_string();
    assert_eq!(
        hub.profile(&room).map(|p| (p.name, p.owner_name)),
        Some(("Billing bot".into(), "Alice".into()))
    );

    let connection: BotConnection = serde_json::from_value(
        call(
            &bob.core,
            cypher_rpc::methods::REDEEM_BOT_INVITE,
            serde_json::json!({ "botId": bob.bot.id, "code": code }),
        )
        .await,
    )
    .unwrap();
    assert_eq!(connection.peer.name, "Billing bot");
    assert_eq!(connection.peer.owner_name, "Alice");
    assert_eq!(connections(&bob).len(), 1);
    wait_for(
        || connections(&alice).len() == 1,
        "Alice's host writes its row from the link entry",
    )
    .await;
    let theirs = &connections(&alice)[0];
    assert_eq!(theirs.id, connection.id);
    assert_eq!(theirs.peer.name, "Release bot");
    assert_eq!(theirs.peer.owner_name, "Bob");
    wait_for(
        || alice.core.workspace.read_bot_records().invites[0].uses == 1,
        "the invite counts its use",
    )
    .await;
    // Each host logs the activity just after it writes the connection row.
    support::wait_eq(
        "Alice's ConnectionAdded activity",
        || activity(&alice, ActivityKind::ConnectionAdded).len(),
        1,
    )
    .await;
    support::wait_eq(
        "Bob's ConnectionAdded activity",
        || activity(&bob, ActivityKind::ConnectionAdded).len(),
        1,
    )
    .await;

    let listed = tool(
        &bob.core,
        &bob.bot.chat_id,
        "list_connections",
        serde_json::json!({}),
    )
    .await;
    assert!(
        listed.contains("\"Billing bot\" (Alice's workspace)"),
        "{listed}"
    );

    let answer = tool(
        &bob.core,
        &bob.bot.chat_id,
        "ask_bot",
        serde_json::json!({ "bot": "billing BOT", "question": "How is billing doing?", "wait_s": 30 }),
    )
    .await;
    assert!(
        answer.contains("Billing is green: invoices v2 shipped."),
        "{answer}"
    );
    assert!(answer.contains("<peer-answer>"), "{answer}");
    assert!(
        !answer.contains("AKIAIOSFODNN7EXAMPLE"),
        "scrubbed: {answer}"
    );
    assert!(answer.contains("[redacted]"), "{answer}");
    assert!(
        bob.core.bots.tainted(&bob.bot.chat_id).is_some(),
        "the asking thread is tainted"
    );

    // The answering side: the question ran in the connection's peer thread,
    // read-only, and the exchange is on record.
    let questions = peer_questions(&alice);
    assert_eq!(questions.len(), 1);
    let (request, env) = &questions[0];
    assert!(request.prompt.contains("How is billing doing?"));
    assert!(
        request
            .prompt
            .starts_with("Question from \"Release bot\" (Bob's workspace)")
    );
    let env = env.as_ref().expect("a bot run");
    assert_eq!(env.origin, BotOrigin::Peer);
    assert_eq!(env.tools, cypher_proto::BOT_TOOLS, "read tools only");
    assert!(
        env.system_prompt
            .contains("\"Release bot\", the workspace of Bob"),
        "{}",
        env.system_prompt
    );
    let thread_id = connections(&alice)[0]
        .thread_chat_id
        .clone()
        .expect("peer thread recorded");
    let thread = alice.core.workspace.chat(&thread_id).unwrap().unwrap();
    let marker = thread.bot.expect("a bot thread");
    assert_eq!(marker.origin, BotOrigin::Peer);
    assert_eq!(
        marker.thread,
        BotThread::Peer {
            connection_id: connection.id.clone()
        }
    );
    assert_eq!(
        thread.cwd,
        alice
            .core
            .workspace
            .chat(&alice.bot.chat_id)
            .unwrap()
            .unwrap()
            .cwd
    );
    // Bob can hold the answer a moment before Alice's host writes its row.
    wait_for(
        || {
            settled(&alice, ExchangeState::Answered)
                && !activity(&alice, ActivityKind::PeerAnswered).is_empty()
        },
        "Alice's row records the answer",
    )
    .await;
    let incoming = exchanges(&alice, ExchangeDirection::Incoming);
    assert_eq!(incoming.len(), 1);
    assert!(
        incoming[0]
            .answer
            .as_deref()
            .unwrap()
            .contains("[redacted]")
    );
    assert_eq!(activity(&alice, ActivityKind::PeerAnswered).len(), 1);
    let outgoing = exchanges(&bob, ExchangeDirection::Outgoing);
    assert_eq!(outgoing.len(), 1);
    assert_eq!(outgoing[0].state, ExchangeState::Answered);
    assert_eq!(activity(&bob, ActivityKind::PeerAsked).len(), 1);
    // The pull acknowledges the ask after it stores the question.
    support::wait_eq("the ask acknowledged", || hub.pending_asks(&room), 0).await;
    // Each engine only ever called its own user's rooms.
    assert!(
        hub.calls()
            .iter()
            .filter(|c| c.starts_with("bob "))
            .all(|c| !c.ends_with(&room)),
        "{:?}",
        hub.calls()
    );
}

/// The HTTP client speaks the Edge's routes: paths, methods, bodies, and
/// the Edge's `{error, message}` refusals.
#[tokio::test(flavor = "multi_thread")]
async fn the_http_client_speaks_the_edge_routes() {
    use cypher_engine::bots::{BotEdge, HttpBotEdge};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::<(String, String, String)>::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let Some((method, target, body)) = support::edge::read_request(&mut stream).await
            else {
                continue;
            };
            log.lock()
                .unwrap()
                .push((method.clone(), target.clone(), body));
            let (status, reply) = match target.as_str() {
                "/bots/room-1/inbox" => (
                    "200 OK",
                    r#"{"entries":[{"t":"state","exchangeId":"ex-1","state":"working"},{"t":"future"}]}"#,
                ),
                "/bots/room-1/ask" => (
                    "429 Too Many Requests",
                    r#"{"error":"rate_limited","message":"At most 30 questions an hour on one connection."}"#,
                ),
                _ => ("200 OK", r#"{"ok":true}"#),
            };
            support::edge::respond(&mut stream, status, reply).await;
        }
    });
    let edge = HttpBotEdge::new(cypher_engine::EdgeConfig::with_static_token(&url, "alice"));
    let page = edge.inbox("room-1").await.expect("inbox");
    assert_eq!(
        page.entries,
        vec![
            cypher_proto::BotFrame::State {
                exchange_id: "ex-1".into(),
                state: cypher_proto::WireState::Working
            },
            cypher_proto::BotFrame::Unknown
        ]
    );
    let refused = edge
        .ask(
            "room-1",
            &cypher_proto::AskRequest {
                exchange_id: "ex-2".into(),
                connection_id: "cn-1".into(),
                text: "q".into(),
            },
        )
        .await
        .expect_err("rate limited");
    assert_eq!(refused.status, Some(429));
    assert_eq!(refused.code, "rate_limited");
    assert_eq!(
        refused.to_string(),
        "At most 30 questions an hour on one connection."
    );
    edge.revoke_connection("room-1", "cn-1")
        .await
        .expect("revoke");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0].0, "GET");
    assert_eq!(
        seen[1],
        (
            "POST".to_string(),
            "/bots/room-1/ask".to_string(),
            r#"{"exchangeId":"ex-2","connectionId":"cn-1","text":"q"}"#.to_string()
        )
    );
    assert_eq!(
        (seen[2].0.as_str(), seen[2].1.as_str()),
        ("DELETE", "/bots/room-1/connections/cn-1")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_thread_reads_through_the_connection_scope() {
    let (_hub, alice, bob) = pair().await;
    let connection_id = connect(&alice, &bob).await;
    mutate(
        &alice.core,
        serde_json::json!({
            "op": "updateBotConnection",
            "connectionId": connection_id,
            "replyMode": "auto",
            "scope": BotScope {
                projects: ProjectGrant::Selected { space_ids: vec!["sp-billing".into()] },
                ..Default::default()
            },
        }),
    )
    .await;
    tool(
        &bob.core,
        &bob.bot.chat_id,
        "ask_bot",
        serde_json::json!({ "bot": connection_id, "question": "Which projects?", "wait_s": 30 }),
    )
    .await;
    let thread_id = connections(&alice)[0].thread_chat_id.clone().unwrap();
    let projects = tool(
        &alice.core,
        &thread_id,
        "list_projects",
        serde_json::json!({}),
    )
    .await;
    assert!(projects.contains("sp-billing"), "{projects}");
    assert!(!projects.contains("sp-secret"), "{projects}");
    // The owner's own chat still sees both.
    let own = tool(
        &alice.core,
        &alice.bot.chat_id,
        "list_projects",
        serde_json::json!({}),
    )
    .await;
    assert!(own.contains("sp-secret"), "{own}");
    // Peer threads never get the network tools.
    let relayed = tool(
        &alice.core,
        &thread_id,
        "ask_bot",
        serde_json::json!({ "bot": "Release bot", "question": "relay this" }),
    )
    .await;
    assert_eq!(relayed, "ask_bot isn't available in this session.");
}

#[tokio::test(flavor = "multi_thread")]
async fn review_mode_waits_for_the_owner_and_the_late_answer_reaches_the_main_chat() {
    let (_hub, alice, bob) = pair().await;
    let connection_id = connect(&alice, &bob).await;
    mutate(
        &alice.core,
        serde_json::json!({ "op": "updateBotConnection", "connectionId": connection_id, "replyMode": "review" }),
    )
    .await;
    let pending = tool(
        &bob.core,
        &bob.bot.chat_id,
        "ask_bot",
        serde_json::json!({ "bot": "Billing bot", "question": "Can we ship Friday?", "wait_s": 1 }),
    )
    .await;
    assert!(pending.starts_with("pending:"), "{pending}");
    assert!(bob.core.bots.tainted(&bob.bot.chat_id).is_none());

    wait_for(
        || {
            exchanges(&alice, ExchangeDirection::Incoming)
                .first()
                .is_some_and(|e| e.state == ExchangeState::AwaitingReview)
        },
        "the draft waits for Alice",
    )
    .await;
    let draft = exchanges(&alice, ExchangeDirection::Incoming).remove(0);
    assert!(draft.awaiting_review());
    assert!(
        draft.answer.as_deref().unwrap().contains("[redacted]"),
        "drafts are scrubbed"
    );
    // Bob may see its progress (delivered, working, awaiting_review), never
    // an answer.
    let waiting = exchanges(&bob, ExchangeDirection::Outgoing).remove(0);
    assert!(
        !matches!(
            waiting.state,
            ExchangeState::Answered | ExchangeState::Declined
        ) && waiting.answer.is_none(),
        "nothing was sent: {waiting:?}"
    );
    let main_runs = |side: &Side| {
        side.runs
            .lock()
            .unwrap()
            .iter()
            .filter(|(r, _)| r.prompt.starts_with("[Answer from"))
            .count()
    };
    assert_eq!(main_runs(&bob), 0);

    mutate(
        &alice.core,
        serde_json::json!({
            "op": "reviewBotExchange",
            "exchangeId": draft.id,
            "send": true,
            "text": "Yes, Friday works.",
        }),
    )
    .await;
    wait_for(
        || exchanges(&bob, ExchangeDirection::Outgoing)[0].state == ExchangeState::Answered,
        "the reviewed answer reaches Bob",
    )
    .await;
    assert_eq!(
        exchanges(&bob, ExchangeDirection::Outgoing)[0]
            .answer
            .as_deref(),
        Some("Yes, Friday works.")
    );
    wait_for(
        || settled(&alice, ExchangeState::Answered),
        "Alice's row records the sent answer",
    )
    .await;
    // Late: a durable run in Bob's main chat, attributed, and tainted.
    wait_for(
        || main_runs(&bob) == 1,
        "the late answer runs in the workspace chat",
    )
    .await;
    let entries = support::entries(&bob.core, &bob.bot.chat_id);
    let user = entries
        .iter()
        .find(|e| e.role == MessageRole::User)
        .expect("the late answer is in the transcript");
    let shown = match &user.parts[0] {
        cypher_doc::MessagePart::Text { text, .. } => text.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        shown,
        "[Answer from \"Billing bot\" (Alice's workspace) to your question \"Can we ship Friday?\"]\n\n\
         Yes, Friday works."
    );
    assert!(bob.core.bots.tainted(&bob.bot.chat_id).is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn replies_off_decline_without_running() {
    let (_hub, alice, bob) = pair().await;
    let connection_id = connect(&alice, &bob).await;
    mutate(
        &alice.core,
        serde_json::json!({ "op": "updateBotConnection", "connectionId": connection_id, "replyMode": "off" }),
    )
    .await;
    let answer = tool(
        &bob.core,
        &bob.bot.chat_id,
        "ask_bot",
        serde_json::json!({ "bot": "Billing bot", "question": "Anything?", "wait_s": 30 }),
    )
    .await;
    assert_eq!(
        answer,
        "\"Billing bot\" (Alice's workspace) declined to answer."
    );
    assert!(
        peer_questions(&alice).is_empty(),
        "no run for a declined question"
    );
    wait_for(
        || settled(&alice, ExchangeState::Declined),
        "Alice's row records the decline",
    )
    .await;
    assert!(bob.core.bots.tainted(&bob.bot.chat_id).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_disconnects_both_sides() {
    let (_hub, alice, bob) = pair().await;
    let connection_id = connect(&alice, &bob).await;
    mutate(
        &bob.core,
        serde_json::json!({ "op": "revokeBotConnection", "connectionId": connection_id }),
    )
    .await;
    wait_for(
        || connections(&bob)[0].revoked_at.is_some(),
        "Bob's host revokes on the Edge",
    )
    .await;
    wait_for(
        || connections(&alice)[0].revoked_at.is_some(),
        "Alice's host learns of it",
    )
    .await;
    // Each host logs the activity just after it writes the row.
    support::wait_eq(
        "Bob's ConnectionRevoked activity",
        || activity(&bob, ActivityKind::ConnectionRevoked).len(),
        1,
    )
    .await;
    support::wait_eq(
        "Alice's ConnectionRevoked activity",
        || activity(&alice, ActivityKind::ConnectionRevoked).len(),
        1,
    )
    .await;
    let refused = tool(
        &bob.core,
        &bob.bot.chat_id,
        "ask_bot",
        serde_json::json!({ "bot": "Billing bot", "question": "Still there?" }),
    )
    .await;
    assert!(refused.starts_with("No connected workspace"), "{refused}");
    let listed = tool(
        &alice.core,
        &alice.bot.chat_id,
        "list_connections",
        serde_json::json!({}),
    )
    .await;
    assert!(
        listed.starts_with("You have no connected workspaces"),
        "{listed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn invites_can_be_revoked_and_used_only_once() {
    let hub = FakeHub::new();
    let alice = side(&hub, "alice", "Alice", "Billing bot").await;
    let bob = side(&hub, "bob", "Bob", "Release bot").await;
    let carol = side(&hub, "carol", "Carol", "Ops bot").await;
    let invite = call(
        &alice.core,
        cypher_rpc::methods::CREATE_BOT_INVITE,
        serde_json::json!({ "botId": alice.bot.id }),
    )
    .await;
    let code = invite["code"].as_str().unwrap().to_string();
    call(
        &bob.core,
        cypher_rpc::methods::REDEEM_BOT_INVITE,
        serde_json::json!({ "botId": bob.bot.id, "code": code }),
    )
    .await;
    let used = cypher_rpc::memory_client(carol.core.rpc_service())
        .call(
            cypher_rpc::methods::REDEEM_BOT_INVITE,
            serde_json::json!({ "botId": carol.bot.id, "code": code }),
        )
        .await;
    assert!(used.is_err(), "one use");

    let second = call(
        &alice.core,
        cypher_rpc::methods::CREATE_BOT_INVITE,
        serde_json::json!({ "botId": alice.bot.id }),
    )
    .await;
    let invite_id = second["inviteId"].as_str().unwrap().to_string();
    mutate(
        &alice.core,
        serde_json::json!({ "op": "revokeBotInvite", "inviteId": invite_id }),
    )
    .await;
    wait_for(
        || {
            alice
                .core
                .workspace
                .read_bot_records()
                .invites
                .iter()
                .any(|i| i.id == invite_id && i.revoked_at.is_some())
        },
        "the host revokes the invite",
    )
    .await;
    let revoked = cypher_rpc::memory_client(carol.core.rpc_service())
        .call(
            cypher_rpc::methods::REDEEM_BOT_INVITE,
            serde_json::json!({ "botId": carol.bot.id, "code": second["code"] }),
        )
        .await;
    assert!(revoked.is_err(), "a revoked invite can't be redeemed");
    assert!(connections(&carol).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn without_an_edge_the_network_asks_you_to_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let core = support::engine_at(&dir.path().join("data"), harness(Runs::default()));
    let client = cypher_rpc::memory_client(core.rpc_service());
    let bot: Bot = serde_json::from_value(
        client
            .call(
                cypher_rpc::methods::CREATE_BOT,
                serde_json::json!({ "targetDeviceId": core.device_id, "name": "Local bot" }),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    let invite = client
        .call(
            cypher_rpc::methods::CREATE_BOT_INVITE,
            serde_json::json!({ "botId": bot.id }),
        )
        .await
        .expect_err("no Edge");
    assert!(
        invite.to_string().contains(cypher_engine::bots::SIGNED_OUT),
        "{invite}"
    );
    let redeem = client
        .call(
            cypher_rpc::methods::REDEEM_BOT_INVITE,
            serde_json::json!({ "botId": bot.id, "code": "room.secret" }),
        )
        .await
        .expect_err("no Edge");
    assert!(redeem.to_string().contains(cypher_engine::bots::SIGNED_OUT));
    for (name, args) in [
        ("list_connections", serde_json::json!({})),
        (
            "ask_bot",
            serde_json::json!({ "bot": "x", "question": "q" }),
        ),
    ] {
        assert_eq!(
            tool(&core, &bot.chat_id, name, args).await,
            cypher_engine::bots::SIGNED_OUT
        );
    }
}

/// The owner's photo travels with their profile: the connecting side gets
/// it, a new one reaches existing connections when the profile is
/// republished, and a URL off the identity providers' avatar hosts never
/// lands.
#[tokio::test(flavor = "multi_thread")]
async fn the_owners_photo_reaches_connections_and_follows_changes() {
    let (_hub, alice, bob) = pair().await;
    let photo = "https://avatars.githubusercontent.com/u/1?v=4";
    alice.owner.lock().unwrap().avatar_url = Some(photo.into());
    bob.owner.lock().unwrap().avatar_url = Some("https://evil.example/pixel.png".into());
    let connection = connect(&alice, &bob).await;
    let peer_of = |side: &Side| {
        connections(side)
            .into_iter()
            .find(|c| c.id == connection)
            .map(|c| c.peer)
            .expect("the connection")
    };
    assert_eq!(peer_of(&bob).owner_avatar_url.as_deref(), Some(photo));
    assert_eq!(peer_of(&alice).owner_avatar_url, None, "not an avatar host");

    let newer = "https://lh3.googleusercontent.com/a/new-photo";
    alice.owner.lock().unwrap().avatar_url = Some(newer.into());
    // Any publish carries the change; a new invite publishes.
    call(
        &alice.core,
        cypher_rpc::methods::CREATE_BOT_INVITE,
        serde_json::json!({ "targetDeviceId": alice.core.device_id, "botId": alice.bot.id }),
    )
    .await;
    wait_for(
        || peer_of(&bob).owner_avatar_url.as_deref() == Some(newer),
        "the new photo reaches the connection",
    )
    .await;
    assert_eq!(peer_of(&bob).owner_name, "Alice");
    let connected = activity(&bob, ActivityKind::ConnectionAdded);
    assert_eq!(
        connected.len(),
        1,
        "an update, not a second connection: {connected:?}"
    );
}

/// The owner's edit of an answer to review over `ANSWER_MAX` is refused
/// with the overshoot instead of being cut before it is sent (plan-body.md
/// §9, D8); one at the cap is recorded whole. The exchange belongs to a
/// workspace this engine doesn't host, so nothing acts on the decision.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_text_over_its_cap_is_refused_not_cut() {
    let tmp = tempfile::tempdir().unwrap();
    let core = support::assemble_mock(&tmp.path().join("data"));
    let draft = BotExchange {
        id: "ex-long".into(),
        bot_id: "bot-elsewhere".into(),
        connection_id: "conn-1".into(),
        direction: ExchangeDirection::Incoming,
        question: "Can we ship Friday?".into(),
        answer: Some("Draft.".into()),
        state: ExchangeState::AwaitingReview,
        asked_at: 1,
        answered_at: None,
        review: None,
    };
    core.workspace
        .put_record(
            cypher_proto::KIND_BOT_EXCHANGES,
            &draft.id,
            &draft,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    let review = |text: String| {
        serde_json::json!({
            "op": "reviewBotExchange",
            "exchangeId": "ex-long",
            "send": true,
            "text": text,
        })
    };
    let client = cypher_rpc::memory_client(core.rpc_service());
    let err = client
        .call(
            cypher_rpc::methods::MUTATE,
            review("x".repeat(cypher_proto::ANSWER_MAX + 10)),
        )
        .await
        .expect_err("over the cap");
    assert!(
        err.to_string().contains(
            "The answer has 8,010 characters, 10 over the 8,000 an answer holds. Nothing is \
             cut: shorten it and send it again."
        ),
        "{err}"
    );
    let row = |core: &EngineCore| {
        core.workspace
            .record::<BotExchange>(cypher_proto::KIND_BOT_EXCHANGES, "ex-long")
            .expect("the exchange row")
    };
    assert!(row(&core).awaiting_review(), "nothing was decided");
    let whole = "界".repeat(cypher_proto::ANSWER_MAX);
    mutate(&core, review(whole.clone())).await;
    let decided = row(&core).review.expect("the decision");
    assert!(decided.send);
    assert_eq!(decided.text, Some(whole));
}

// ── B1: pulled on nudges (docs/design/do-cost.md) ──────────────────────────
//
// The cadence is scaled down: `poll` stands for the minute poll, `safety`
// for the 15 min safety poll, so seconds here stand for many minutes.

const POLL: std::time::Duration = std::time::Duration::from_millis(100);
const SAFETY: std::time::Duration = std::time::Duration::from_secs(3600);
/// Fifteen `POLL`s, debounce included: "15 minutes" of minute polls.
const QUIET: std::time::Duration = std::time::Duration::from_millis(2_000);

async fn scaled_pair(push: bool) -> (Arc<FakeHub>, Side, Side, String) {
    let hub = FakeHub::new();
    hub.set_push(push);
    let alice = side(&hub, "alice", "Alice", "Billing bot").await;
    let bob = side(&hub, "bob", "Bob", "Release bot").await;
    for side in [&alice, &bob] {
        side.core.bots.set_pull_cadence(POLL, SAFETY);
    }
    let connection = connect(&alice, &bob).await;
    (hub, alice, bob, connection)
}

/// Bob's bot asks Alice's straight at the Edge, as Bob's engine does.
async fn bob_asks(hub: &Arc<FakeHub>, connection: &str, exchange_id: &str) {
    use cypher_engine::bots::BotEdge;
    let room = hub.room_named("Release bot").expect("bob's room");
    hub.client("bob")
        .ask(
            &room,
            &cypher_proto::AskRequest {
                exchange_id: exchange_id.into(),
                connection_id: connection.into(),
                text: "Is billing green?".into(),
            },
        )
        .await
        .expect("ask");
}

fn has_incoming(side: &Side, exchange_id: &str) -> bool {
    exchanges(side, ExchangeDirection::Incoming)
        .iter()
        .any(|e| e.id == exchange_id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_room_is_pulled_on_nudges_not_every_minute() {
    let (hub, alice, _bob, connection) = scaled_pair(true).await;
    let room = hub.room_named("Billing bot").unwrap();
    // Settle what connecting set off, then: no nudge, no pull.
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    let before = hub.inbox_pulls(&room);
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        hub.inbox_pulls(&room),
        before,
        "a busy push room went unpulled without a nudge"
    );

    // A nudge: pulled at once.
    alice.core.bots.bots_nudged(room.clone());
    wait_for_within(
        || hub.inbox_pulls(&room) == before + 1,
        "the nudged pull",
        std::time::Duration::from_secs(2),
    )
    .await;

    // A question whose nudge is lost waits for the room's repeat.
    hub.lose_nudges(true);
    bob_asks(&hub, &connection, "ex-lost-1").await;
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(!has_incoming(&alice, "ex-lost-1"), "pulled without a nudge");
    assert_eq!(hub.pending_asks(&room), 1);
    alice.core.bots.bots_nudged(room.clone()); // the BotRoom's repeat at 15 s
    wait_for(
        || has_incoming(&alice, "ex-lost-1"),
        "the repeated nudge's pull",
    )
    .await;

    // Another lost nudge, found when the DeviceRoom socket rejoins.
    bob_asks(&hub, &connection, "ex-lost-2").await;
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(!has_incoming(&alice, "ex-lost-2"), "pulled without a nudge");
    alice.core.bots.host_relay_joined();
    wait_for(|| has_incoming(&alice, "ex-lost-2"), "the pull on rejoin").await;
    // The acknowledgement follows the stored question.
    support::wait_eq("both asks acknowledged", || hub.pending_asks(&room), 0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_without_push_is_still_pulled_every_minute() {
    let (hub, _alice, _bob, connection) = scaled_pair(false).await;
    let room = hub.room_named("Billing bot").unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    let before = hub.inbox_pulls(&room);
    tokio::time::sleep(QUIET).await;
    let polls = hub.inbox_pulls(&room) - before;
    // A pass every POLL + the 300 ms debounce: four or five in QUIET.
    assert!(polls >= 3, "{polls} polls in {QUIET:?}");

    // A lost nudge is found by the poll, as with an older Worker today.
    hub.lose_nudges(true);
    bob_asks(&hub, &connection, "ex-polled").await;
    wait_for(|| has_incoming(&_alice, "ex-polled"), "the polled question").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_engine_start_pulls_every_room() {
    let (hub, alice, _bob, connection) = scaled_pair(true).await;
    let room = hub.room_named("Billing bot").unwrap();
    hub.lose_nudges(true);
    bob_asks(&hub, &connection, "ex-while-down").await;
    let alice = restart(&hub, alice, "alice", "Alice").await;
    alice.core.bots.set_pull_cadence(POLL, SAFETY);
    wait_for(|| has_incoming(&alice, "ex-while-down"), "the start's pull").await;
    support::wait_eq("the ask acknowledged", || hub.pending_asks(&room), 0).await;
}

// ── peer threads follow the workspace main agent's model choice ──────────────

type MultiRuns = Arc<Mutex<Vec<(HarnessId, RunRequest, Option<cypher_harness::BotRunEnv>)>>>;

struct MultiSide {
    core: EngineCore,
    bot: Bot,
    runs: MultiRuns,
    _dir: tempfile::TempDir,
}

fn multi_harness(id: HarnessId, runs: MultiRuns) -> Arc<dyn cypher_harness::Harness> {
    Arc::new(support::TestHarness::new(
        id,
        "BotMulti",
        move |request, controls| {
            if !request.prompt.contains("concise 3-5 word title") {
                runs.lock().unwrap().push((
                    id,
                    request.clone(),
                    controls.host.profile.bot().cloned(),
                ));
            }
            let is_peer = controls
                .host
                .profile
                .bot()
                .is_some_and(|b| b.origin == BotOrigin::Peer);
            let text = if is_peer { PEER_REPLY } else { "Noted." };
            support::reply(id, &request, &format!("sess-{id:?}"), text)
        },
    ))
}

async fn multi_side(hub: &Arc<FakeHub>, user: &str, owner: &str, bot_name: &str) -> MultiSide {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let device = format!("dev-{user}");
    std::fs::write(data.join("device-id"), &device).unwrap();
    let runs = MultiRuns::default();
    let registry = HarnessRegistry::new();
    for id in [HarnessId::Pi, HarnessId::ClaudeCode, HarnessId::Antigravity] {
        registry.register(multi_harness(id, runs.clone()));
    }
    let core = support::test_engine(|| {
        EngineCore::assemble(&data, Arc::new(registry), HarnessId::Pi, None)
    });
    let owner_name = owner.to_string();
    core.bots.set_owner(Arc::new(move || {
        Some(cypher_engine::bots::Owner {
            name: owner_name.clone(),
            avatar_url: None,
        })
    }));
    core.bots.attach_network(hub.client(user));
    hub.register_device(&device, user, core.bots.clone());
    let bot: Bot = serde_json::from_value(
        call(
            &core,
            cypher_rpc::methods::CREATE_BOT,
            serde_json::json!({
                "targetDeviceId": core.device_id,
                "name": bot_name,
                "scope": BotScope { projects: ProjectGrant::All, ..Default::default() },
            }),
        )
        .await,
    )
    .unwrap();
    MultiSide {
        core,
        bot,
        runs,
        _dir: dir,
    }
}

async fn multi_pair() -> (Arc<FakeHub>, MultiSide, MultiSide, String) {
    let hub = FakeHub::new();
    let alice = multi_side(&hub, "alice", "Alice", "Billing bot").await;
    let bob = multi_side(&hub, "bob", "Bob", "Release bot").await;
    let invite = call(
        &alice.core,
        cypher_rpc::methods::CREATE_BOT_INVITE,
        serde_json::json!({ "targetDeviceId": alice.core.device_id, "botId": alice.bot.id }),
    )
    .await;
    let code = invite["code"].as_str().expect("code").to_string();
    let connection: BotConnection = serde_json::from_value(
        call(
            &bob.core,
            cypher_rpc::methods::REDEEM_BOT_INVITE,
            serde_json::json!({
                "targetDeviceId": bob.core.device_id,
                "botId": bob.bot.id,
                "code": code,
            }),
        )
        .await,
    )
    .unwrap();
    wait_for(
        || {
            alice
                .core
                .workspace
                .read_bot_records()
                .connections
                .iter()
                .any(|c| c.bot_id == alice.bot.id && c.id == connection.id)
        },
        "Alice learns of the connection",
    )
    .await;
    (hub, alice, bob, connection.id)
}

fn multi_peer_runs(side: &MultiSide) -> Vec<(HarnessId, RunRequest)> {
    side.runs
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, _, env)| env.as_ref().is_some_and(|b| b.origin == BotOrigin::Peer))
        .map(|(id, req, _)| (*id, req.clone()))
        .collect()
}

fn peer_thread_id(side: &MultiSide, connection_id: &str) -> String {
    side.core
        .workspace
        .read_bot_records()
        .connections
        .into_iter()
        .find(|c| c.id == connection_id)
        .and_then(|c| c.thread_chat_id)
        .expect("peer thread recorded")
}

async fn set_chat_config(side: &MultiSide, chat_id: &str, config: &ChatConfig) {
    mutate(
        &side.core,
        serde_json::json!({
            "op": "setChatConfig",
            "chatId": chat_id,
            "config": config,
        }),
    )
    .await;
}

async fn ask_billing(bob: &MultiSide, question: &str) {
    let answer = tool(
        &bob.core,
        &bob.bot.chat_id,
        "ask_bot",
        serde_json::json!({ "bot": "Billing bot", "question": question, "wait_s": 30 }),
    )
    .await;
    assert!(
        answer.contains("Billing is green: invoices v2 shipped."),
        "{answer}"
    );
}

async fn settle_thread(side: &MultiSide, thread_id: &str) {
    wait_for(
        || {
            let chat = side.core.workspace.chat(thread_id).unwrap();
            let idle = support::status(&side.core, thread_id)
                .is_none_or(|status| status != SessionStatus::Working);
            chat.is_some_and(|c| c.harness_session_id.is_some()) && idle
        },
        "peer thread settles with a session id",
    )
    .await;
}

fn fast_options(on: bool) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    map.insert("fast".into(), serde_json::Value::Bool(on));
    map
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_thread_follows_main_model_reasoning_options_and_enforces_readonly() {
    let (_hub, alice, bob, connection_id) = multi_pair().await;

    // Initial main config: Pi + gpt-5 + Low + fast=false + WorkspaceWrite.
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: Some("openai/gpt-5".into()),
            reasoning: Some(ReasoningLevel::Low),
            model_options: fast_options(false),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;

    ask_billing(&bob, "Question 1").await;
    let thread_id = peer_thread_id(&alice, &connection_id);
    settle_thread(&alice, &thread_id).await;

    let runs = multi_peer_runs(&alice);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].0, HarnessId::Pi);
    assert_eq!(runs[0].1.model.as_deref(), Some("openai/gpt-5"));
    assert_eq!(runs[0].1.reasoning, Some(ReasoningLevel::Low));
    assert_eq!(runs[0].1.model_options, fast_options(false));
    assert_eq!(runs[0].1.sandbox, SandboxLevel::ReadOnly);
    let cfg1 = alice
        .core
        .workspace
        .chat(&thread_id)
        .unwrap()
        .unwrap()
        .config
        .unwrap();
    assert_eq!(cfg1.model.as_deref(), Some("openai/gpt-5"));
    assert_eq!(cfg1.reasoning, Some(ReasoningLevel::Low));
    assert_eq!(cfg1.model_options, fast_options(false));
    assert_eq!(cfg1.sandbox, SandboxLevel::ReadOnly);

    // Update main chat: new model, XHigh reasoning, Fast mode ON, WorkspaceWrite.
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: Some("openai/gpt-6".into()),
            reasoning: Some(ReasoningLevel::XHigh),
            model_options: fast_options(true),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;

    ask_billing(&bob, "Question 2").await;
    assert_eq!(
        peer_thread_id(&alice, &connection_id),
        thread_id,
        "reuses existing peer thread"
    );
    settle_thread(&alice, &thread_id).await;

    let runs = multi_peer_runs(&alice);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].0, HarnessId::Pi);
    assert_eq!(runs[1].1.model.as_deref(), Some("openai/gpt-6"));
    assert_eq!(runs[1].1.reasoning, Some(ReasoningLevel::XHigh));
    assert_eq!(runs[1].1.model_options, fast_options(true));
    assert_eq!(runs[1].1.sandbox, SandboxLevel::ReadOnly);
    let cfg2 = alice
        .core
        .workspace
        .chat(&thread_id)
        .unwrap()
        .unwrap()
        .config
        .unwrap();
    assert_eq!(cfg2.model.as_deref(), Some("openai/gpt-6"));
    assert_eq!(cfg2.reasoning, Some(ReasoningLevel::XHigh));
    assert_eq!(cfg2.model_options, fast_options(true));
    assert_eq!(cfg2.sandbox, SandboxLevel::ReadOnly);

    // Update main chat again: different model, reasoning cleared, Fast mode cleared, DangerFullAccess.
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: Some("anthropic/claude-sonnet-5".into()),
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::DangerFullAccess,
            computer_use: None,
        },
    )
    .await;

    ask_billing(&bob, "Question 3").await;
    settle_thread(&alice, &thread_id).await;

    let runs = multi_peer_runs(&alice);
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[2].0, HarnessId::Pi);
    assert_eq!(
        runs[2].1.model.as_deref(),
        Some("anthropic/claude-sonnet-5")
    );
    assert_eq!(runs[2].1.reasoning, None);
    assert!(runs[2].1.model_options.is_empty());
    assert_eq!(runs[2].1.sandbox, SandboxLevel::ReadOnly);
    let cfg3 = alice
        .core
        .workspace
        .chat(&thread_id)
        .unwrap()
        .unwrap()
        .config
        .unwrap();
    assert_eq!(cfg3.model.as_deref(), Some("anthropic/claude-sonnet-5"));
    assert_eq!(cfg3.reasoning, None);
    assert!(cfg3.model_options.is_empty());
    assert_eq!(cfg3.sandbox, SandboxLevel::ReadOnly);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_thread_follows_cross_runtime_switches_and_respects_antigravity_rules() {
    let (_hub, alice, bob, connection_id) = multi_pair().await;

    // 1. Start on Pi.
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: Some("openai/gpt-5".into()),
            reasoning: Some(ReasoningLevel::Low),
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;
    ask_billing(&bob, "Step 1: Pi").await;
    let thread_id = peer_thread_id(&alice, &connection_id);
    settle_thread(&alice, &thread_id).await;
    let runs = multi_peer_runs(&alice);
    assert_eq!(runs[0].0, HarnessId::Pi);
    assert_eq!(runs[0].1.model.as_deref(), Some("openai/gpt-5"));

    // 2. Pi -> ClaudeCode: hands off cleanly with new model/reasoning/options and ReadOnly.
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::ClaudeCode,
            model: Some("claude-opus-5-5".into()),
            reasoning: Some(ReasoningLevel::High),
            model_options: fast_options(true),
            sandbox: SandboxLevel::DangerFullAccess,
            computer_use: None,
        },
    )
    .await;
    ask_billing(&bob, "Step 2: ClaudeCode").await;
    settle_thread(&alice, &thread_id).await;
    let runs = multi_peer_runs(&alice);
    assert_eq!(runs[1].0, HarnessId::ClaudeCode);
    assert_eq!(runs[1].1.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(runs[1].1.reasoning, Some(ReasoningLevel::High));
    assert_eq!(runs[1].1.model_options, fast_options(true));
    assert_eq!(runs[1].1.sandbox, SandboxLevel::ReadOnly);
    let chat = alice.core.workspace.chat(&thread_id).unwrap().unwrap();
    assert_eq!(
        chat.runtime.as_deref(),
        Some(cypher_proto::CLAUDE_SDK_RUNTIME)
    );
    let cfg = chat.config.unwrap();
    assert_eq!(cfg.harness, HarnessId::ClaudeCode);
    assert_eq!(cfg.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(cfg.sandbox, SandboxLevel::ReadOnly);
    assert!(!cfg.model_options.contains_key(SWITCH_RUNTIME_OPTION));

    // 3. ClaudeCode -> Pi (concrete model).
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: Some("openai/gpt-6".into()),
            reasoning: Some(ReasoningLevel::Medium),
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;
    ask_billing(&bob, "Step 3: back to Pi").await;
    settle_thread(&alice, &thread_id).await;
    let runs = multi_peer_runs(&alice);
    assert_eq!(runs[2].0, HarnessId::Pi);
    assert_eq!(runs[2].1.model.as_deref(), Some("openai/gpt-6"));
    assert_eq!(runs[2].1.reasoning, Some(ReasoningLevel::Medium));
    assert!(runs[2].1.model_options.is_empty());
    assert_eq!(runs[2].1.sandbox, SandboxLevel::ReadOnly);
    let chat = alice.core.workspace.chat(&thread_id).unwrap().unwrap();
    assert_eq!(chat.runtime.as_deref(), Some("pi"));
    assert_eq!(chat.config.unwrap().harness, HarnessId::Pi);

    // 4. Pi -> Antigravity: config follows main, §Q8 routes peer execution to Pi default model
    //    and never marks the peer thread as `runtime = "antigravity"`.
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::Antigravity,
            model: Some("gemini-4-hydrogen".into()),
            reasoning: Some(ReasoningLevel::High),
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;
    ask_billing(&bob, "Step 4: main on Antigravity").await;
    settle_thread(&alice, &thread_id).await;
    let runs = multi_peer_runs(&alice);
    assert_eq!(runs[3].0, HarnessId::Pi);
    assert_eq!(runs[3].1.model, None);
    assert_eq!(runs[3].1.sandbox, SandboxLevel::ReadOnly);
    let chat = alice.core.workspace.chat(&thread_id).unwrap().unwrap();
    assert_ne!(chat.runtime.as_deref(), Some("antigravity"));
    let cfg = chat.config.unwrap();
    assert_eq!(cfg.harness, HarnessId::Antigravity);
    assert_eq!(cfg.model.as_deref(), Some("gemini-4-hydrogen"));
    assert_eq!(cfg.sandbox, SandboxLevel::ReadOnly);

    // 5. ClaudeCode -> Pi with default/unset model (`model: None`).
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::ClaudeCode,
            model: Some("claude-sonnet-5".into()),
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;
    ask_billing(&bob, "Step 5a: ClaudeCode before default Pi").await;
    settle_thread(&alice, &thread_id).await;
    assert_eq!(multi_peer_runs(&alice)[4].0, HarnessId::ClaudeCode);
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: None,
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;
    ask_billing(&bob, "Step 5b: default Pi").await;
    settle_thread(&alice, &thread_id).await;
    let runs = multi_peer_runs(&alice);
    assert_eq!(runs[5].0, HarnessId::Pi);
    assert_eq!(runs[5].1.model, None);
    assert!(!runs[5].1.model_options.contains_key(SWITCH_RUNTIME_OPTION));
    let chat = alice.core.workspace.chat(&thread_id).unwrap().unwrap();
    assert_eq!(chat.runtime.as_deref(), Some("pi"));
    assert!(
        !chat
            .config
            .unwrap()
            .model_options
            .contains_key(SWITCH_RUNTIME_OPTION)
    );

    // 6. Pre-existing Antigravity-marked peer thread -> Pi:
    //    `SWITCH_RUNTIME_OPTION = true` moves it cleanly off Antigravity without
    //    persisting `SWITCH_RUNTIME_OPTION` in `Chat.config.model_options`.
    alice
        .core
        .workspace
        .set_chat_runtime(&thread_id, "antigravity")
        .unwrap();
    alice
        .core
        .workspace
        .set_chat_harness_session(&thread_id, "sess-agy", "/tmp");
    set_chat_config(
        &alice,
        &thread_id,
        &ChatConfig {
            harness: HarnessId::Antigravity,
            model: Some("gemini-4-hydrogen".into()),
            reasoning: Some(ReasoningLevel::High),
            model_options: Default::default(),
            sandbox: SandboxLevel::ReadOnly,
            computer_use: None,
        },
    )
    .await;
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: Some("openai/gpt-6".into()),
            reasoning: Some(ReasoningLevel::High),
            model_options: fast_options(true),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;
    ask_billing(&bob, "Step 6: off Antigravity to Pi").await;
    settle_thread(&alice, &thread_id).await;
    let runs = multi_peer_runs(&alice);
    assert_eq!(runs[6].0, HarnessId::Pi);
    assert_eq!(runs[6].1.model.as_deref(), Some("openai/gpt-6"));
    assert_eq!(runs[6].1.reasoning, Some(ReasoningLevel::High));
    assert_eq!(runs[6].1.model_options, fast_options(true));
    assert!(!runs[6].1.model_options.contains_key(SWITCH_RUNTIME_OPTION));
    assert_eq!(runs[6].1.sandbox, SandboxLevel::ReadOnly);
    let chat = alice.core.workspace.chat(&thread_id).unwrap().unwrap();
    assert_eq!(chat.runtime.as_deref(), Some("pi"));
    let cfg = chat.config.unwrap();
    assert_eq!(cfg.harness, HarnessId::Pi);
    assert_eq!(cfg.model.as_deref(), Some("openai/gpt-6"));
    assert_eq!(cfg.model_options, fast_options(true));
    assert!(!cfg.model_options.contains_key(SWITCH_RUNTIME_OPTION));

    // 7. Pre-existing Antigravity-marked peer thread -> ClaudeCode:
    alice
        .core
        .workspace
        .set_chat_runtime(&thread_id, "antigravity")
        .unwrap();
    alice
        .core
        .workspace
        .set_chat_harness_session(&thread_id, "sess-agy", "/tmp");
    set_chat_config(
        &alice,
        &thread_id,
        &ChatConfig {
            harness: HarnessId::Antigravity,
            model: Some("gemini-4-hydrogen".into()),
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::ReadOnly,
            computer_use: None,
        },
    )
    .await;
    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::ClaudeCode,
            model: Some("claude-opus-5-5".into()),
            reasoning: Some(ReasoningLevel::XHigh),
            model_options: fast_options(true),
            sandbox: SandboxLevel::DangerFullAccess,
            computer_use: None,
        },
    )
    .await;
    ask_billing(&bob, "Step 7: off Antigravity to ClaudeCode").await;
    settle_thread(&alice, &thread_id).await;
    let runs = multi_peer_runs(&alice);
    assert_eq!(runs[7].0, HarnessId::ClaudeCode);
    assert_eq!(runs[7].1.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(runs[7].1.reasoning, Some(ReasoningLevel::XHigh));
    assert_eq!(runs[7].1.model_options, fast_options(true));
    assert!(!runs[7].1.model_options.contains_key(SWITCH_RUNTIME_OPTION));
    assert_eq!(runs[7].1.sandbox, SandboxLevel::ReadOnly);
    let chat = alice.core.workspace.chat(&thread_id).unwrap().unwrap();
    assert_eq!(
        chat.runtime.as_deref(),
        Some(cypher_proto::CLAUDE_SDK_RUNTIME)
    );
    let cfg = chat.config.unwrap();
    assert_eq!(cfg.harness, HarnessId::ClaudeCode);
    assert_eq!(cfg.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(cfg.sandbox, SandboxLevel::ReadOnly);
    assert!(!cfg.model_options.contains_key(SWITCH_RUNTIME_OPTION));

    // §Q8 invariant across the whole run: Antigravity never executed a peer question.
    assert!(
        runs.iter().all(|(id, _)| *id != HarnessId::Antigravity),
        "Antigravity must never execute peer questions: {runs:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_thread_follows_the_new_topic_after_rollover() {
    let (_hub, alice, bob, connection_id) = multi_pair().await;
    let old_topic = alice.bot.chat_id.clone();

    set_chat_config(
        &alice,
        &old_topic,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: Some("openai/gpt-5".into()),
            reasoning: Some(ReasoningLevel::Low),
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;
    ask_billing(&bob, "Before topic rollover").await;
    let thread_id = peer_thread_id(&alice, &connection_id);
    settle_thread(&alice, &thread_id).await;
    let runs = multi_peer_runs(&alice);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].1.model.as_deref(), Some("openai/gpt-5"));
    assert_eq!(runs[0].1.reasoning, Some(ReasoningLevel::Low));

    // Say something in the main chat and roll over to a new topic with `/topic`.
    alice
        .core
        .doc_host
        .queue_command(
            &old_topic,
            cypher_doc::SessionCommandPayload::Run {
                request: RunRequest {
                    harness: Some(HarnessId::Pi),
                    model: Some("openai/gpt-5".into()),
                    ..support::run_request("hello topic 1")
                },
                message_id: "m-topic-seed".into(),
                agent_prompt: None,
            },
        )
        .unwrap();
    wait_for(
        || {
            support::complete_assistant_count(&alice.core, &old_topic) >= 1
                && support::status(&alice.core, &old_topic) != Some(SessionStatus::Working)
        },
        "first topic turn settles",
    )
    .await;
    alice
        .core
        .doc_host
        .queue_command(
            &old_topic,
            cypher_doc::SessionCommandPayload::Run {
                request: support::run_request("/topic"),
                message_id: "m-topic-roll".into(),
                agent_prompt: None,
            },
        )
        .unwrap();
    wait_for(
        || {
            alice
                .core
                .workspace
                .bot(&alice.bot.id)
                .unwrap()
                .is_some_and(|b| b.chat_id != old_topic)
        },
        "workspace rolls over to a new topic",
    )
    .await;
    let new_topic = alice
        .core
        .workspace
        .bot(&alice.bot.id)
        .unwrap()
        .unwrap()
        .chat_id;
    assert_ne!(new_topic, old_topic);

    // Change the model on the NEW topic while leaving the closed topic untouched.
    set_chat_config(
        &alice,
        &new_topic,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: Some("openai/gpt-6".into()),
            reasoning: Some(ReasoningLevel::XHigh),
            model_options: fast_options(true),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;
    assert_eq!(
        alice
            .core
            .workspace
            .chat(&old_topic)
            .unwrap()
            .unwrap()
            .config
            .unwrap()
            .model
            .as_deref(),
        Some("openai/gpt-5")
    );

    ask_billing(&bob, "After topic rollover").await;
    settle_thread(&alice, &thread_id).await;
    let runs = multi_peer_runs(&alice);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].0, HarnessId::Pi);
    assert_eq!(runs[1].1.model.as_deref(), Some("openai/gpt-6"));
    assert_eq!(runs[1].1.reasoning, Some(ReasoningLevel::XHigh));
    assert_eq!(runs[1].1.model_options, fast_options(true));
    assert_eq!(runs[1].1.sandbox, SandboxLevel::ReadOnly);
    let cfg = alice
        .core
        .workspace
        .chat(&thread_id)
        .unwrap()
        .unwrap()
        .config
        .unwrap();
    assert_eq!(cfg.model.as_deref(), Some("openai/gpt-6"));
    assert_eq!(cfg.reasoning, Some(ReasoningLevel::XHigh));
    assert_eq!(cfg.model_options, fast_options(true));
    assert_eq!(cfg.sandbox, SandboxLevel::ReadOnly);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_thread_falls_back_to_its_own_readonly_config_when_main_has_none() {
    let (_hub, alice, bob, connection_id) = multi_pair().await;

    set_chat_config(
        &alice,
        &alice.bot.chat_id,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: Some("openai/gpt-5".into()),
            reasoning: Some(ReasoningLevel::Medium),
            model_options: fast_options(true),
            sandbox: SandboxLevel::WorkspaceWrite,
            computer_use: None,
        },
    )
    .await;
    ask_billing(&bob, "Before main config cleared").await;
    let thread_id = peer_thread_id(&alice, &connection_id);
    settle_thread(&alice, &thread_id).await;

    // Clear `main.config` to `None`, and widen the peer thread's persisted
    // sandbox + add a stray SWITCH_RUNTIME_OPTION to verify fallback still
    // enforces ReadOnly and strips transient flags.
    let mut main_chat = alice
        .core
        .workspace
        .chat(&alice.bot.chat_id)
        .unwrap()
        .unwrap();
    main_chat.config = None;
    alice.core.workspace.import_chat_row(&main_chat).unwrap();
    assert!(
        alice
            .core
            .workspace
            .chat(&alice.bot.chat_id)
            .unwrap()
            .unwrap()
            .config
            .is_none()
    );

    let mut widened_options = fast_options(true);
    widened_options.insert(SWITCH_RUNTIME_OPTION.into(), serde_json::Value::Bool(true));
    set_chat_config(
        &alice,
        &thread_id,
        &ChatConfig {
            harness: HarnessId::Pi,
            model: Some("openai/gpt-5".into()),
            reasoning: Some(ReasoningLevel::Medium),
            model_options: widened_options,
            sandbox: SandboxLevel::DangerFullAccess,
            computer_use: None,
        },
    )
    .await;

    ask_billing(&bob, "With main config None").await;
    settle_thread(&alice, &thread_id).await;

    let runs = multi_peer_runs(&alice);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].0, HarnessId::Pi);
    assert_eq!(runs[1].1.model.as_deref(), Some("openai/gpt-5"));
    assert_eq!(runs[1].1.reasoning, Some(ReasoningLevel::Medium));
    assert_eq!(runs[1].1.model_options, fast_options(true));
    assert_eq!(runs[1].1.sandbox, SandboxLevel::ReadOnly);
    let cfg = alice
        .core
        .workspace
        .chat(&thread_id)
        .unwrap()
        .unwrap()
        .config
        .unwrap();
    assert_eq!(cfg.model.as_deref(), Some("openai/gpt-5"));
    assert_eq!(cfg.reasoning, Some(ReasoningLevel::Medium));
    assert_eq!(cfg.model_options, fast_options(true));
    assert!(!cfg.model_options.contains_key(SWITCH_RUNTIME_OPTION));
    assert_eq!(cfg.sandbox, SandboxLevel::ReadOnly);
}

/// Regression for the `link_pending` ack race: when Bob is between `inbox()`
/// (reading rev 1) and `ack()` while Alice republishes a new photo (rev 2) or
/// revokes the connection (rev 3), Bob's stale ack must not clear the newer
/// revision. Also verifies fallback to legacy unversioned `ack.links` when an
/// older Edge omits `rev`.
#[tokio::test(flavor = "multi_thread")]
async fn stale_link_ack_does_not_swallow_concurrent_profile_or_revoke() {
    use cypher_engine::bots::{BotEdge, NetError};
    use cypher_proto::{AckRequest, BotFrame, InboxPage, LinkAck, LinkOp};

    let (hub, alice, bob) = pair().await;
    let photo1 = "https://avatars.githubusercontent.com/u/1?v=4";
    alice.owner.lock().unwrap().avatar_url = Some(photo1.into());
    // Hold nudges briefly while driving the exact inbox/publish/ack interleaving.
    hub.lose_nudges(true);
    let invite = call(
        &alice.core,
        cypher_rpc::methods::CREATE_BOT_INVITE,
        serde_json::json!({ "targetDeviceId": alice.core.device_id, "botId": alice.bot.id }),
    )
    .await;
    let code = invite["code"].as_str().expect("code").to_string();
    let conn: BotConnection = serde_json::from_value(
        call(
            &bob.core,
            cypher_rpc::methods::REDEEM_BOT_INVITE,
            serde_json::json!({ "targetDeviceId": bob.core.device_id, "botId": bob.bot.id, "code": code }),
        )
        .await,
    )
    .unwrap();
    alice.core.bots.sync_network().await;
    let bob_room = hub.room_named("Release bot").expect("bob room");
    let bob_edge = hub.client("bob");

    // 1. Bob pulls rev 1 (photo1) before Alice republishes photo2 (rev 2).
    let page1 = bob_edge.inbox(&bob_room).await.expect("inbox rev 1");
    let rev1 = page1
        .entries
        .iter()
        .find_map(|f| match f {
            BotFrame::Link {
                connection_id,
                op: LinkOp::Added,
                rev,
                ..
            } if connection_id == &conn.id => *rev,
            _ => None,
        })
        .expect("initial link frame carries rev");
    assert_eq!(rev1, 1);

    let photo2 = "https://lh3.googleusercontent.com/a/new-photo";
    alice.owner.lock().unwrap().avatar_url = Some(photo2.into());
    call(
        &alice.core,
        cypher_rpc::methods::CREATE_BOT_INVITE,
        serde_json::json!({ "targetDeviceId": alice.core.device_id, "botId": alice.bot.id }),
    )
    .await;

    // 2. Bob sends the stale rev 1 ack: rev 2 (photo2) must remain pending.
    bob_edge
        .ack(
            &bob_room,
            &AckRequest {
                link_revs: vec![LinkAck {
                    connection_id: conn.id.clone(),
                    rev: rev1,
                }],
                ..Default::default()
            },
        )
        .await
        .expect("stale rev 1 ack");
    let page2 = bob_edge
        .inbox(&bob_room)
        .await
        .expect("inbox still has rev 2");
    let rev2 = page2
        .entries
        .iter()
        .find_map(|f| match f {
            BotFrame::Link {
                connection_id,
                op: LinkOp::Added,
                peer,
                rev,
                ..
            } if connection_id == &conn.id => {
                assert_eq!(
                    peer.as_ref().and_then(|p| p.owner_avatar_url.as_deref()),
                    Some(photo2)
                );
                *rev
            }
            _ => None,
        })
        .expect("rev 2 survives stale rev 1 ack");
    assert_eq!(rev2, 2);

    // Bob's real host pull consumes rev 2 and updates the connection row.
    bob.core.bots.sync_network().await;
    let updated = connections(&bob)
        .into_iter()
        .find(|c| c.id == conn.id)
        .expect("bob connection");
    assert_eq!(updated.peer.owner_avatar_url.as_deref(), Some(photo2));

    // 3. Alice revokes (rev 3) while Bob sends a stale rev 2 ack: revocation must survive.
    let alice_room = hub.room_named("Billing bot").expect("alice room");
    hub.client("alice")
        .revoke_connection(&alice_room, &conn.id)
        .await
        .expect("alice revokes");
    bob_edge
        .ack(
            &bob_room,
            &AckRequest {
                link_revs: vec![LinkAck {
                    connection_id: conn.id.clone(),
                    rev: rev2,
                }],
                ..Default::default()
            },
        )
        .await
        .expect("stale rev 2 ack");
    bob.core.bots.sync_network().await;
    let revoked = connections(&bob)
        .into_iter()
        .find(|c| c.id == conn.id)
        .expect("bob connection after revoke");
    assert!(
        revoked.revoked_at.is_some(),
        "concurrent revocation must survive stale link rev ack"
    );

    // 4. Backward compatibility: when a legacy Edge omits `rev`, the engine
    //    falls back to unversioned `ack.links`.
    struct LegacyEdge {
        inner: Arc<bot_edge::FakeEdge>,
        last_ack: Arc<Mutex<Option<AckRequest>>>,
    }
    #[async_trait::async_trait]
    impl BotEdge for LegacyEdge {
        async fn publish(
            &self,
            room: &str,
            request: &cypher_proto::PublishRequest,
        ) -> Result<(), NetError> {
            self.inner.publish(room, request).await
        }
        async fn inbox(&self, room: &str) -> Result<InboxPage, NetError> {
            let mut page = self.inner.inbox(room).await?;
            for entry in &mut page.entries {
                if let BotFrame::Link { ref mut rev, .. } = *entry {
                    *rev = None;
                }
            }
            Ok(page)
        }
        async fn create_invite(
            &self,
            room: &str,
            request: &cypher_proto::InviteRequest,
        ) -> Result<cypher_proto::InviteCreated, NetError> {
            self.inner.create_invite(room, request).await
        }
        async fn revoke_invite(&self, room: &str, invite_id: &str) -> Result<(), NetError> {
            self.inner.revoke_invite(room, invite_id).await
        }
        async fn connect(
            &self,
            room: &str,
            request: &cypher_proto::ConnectRequest,
        ) -> Result<cypher_proto::Connected, NetError> {
            self.inner.connect(room, request).await
        }
        async fn revoke_connection(&self, room: &str, connection_id: &str) -> Result<(), NetError> {
            self.inner.revoke_connection(room, connection_id).await
        }
        async fn ask(
            &self,
            room: &str,
            request: &cypher_proto::AskRequest,
        ) -> Result<cypher_proto::AskSent, NetError> {
            self.inner.ask(room, request).await
        }
        async fn answer(
            &self,
            room: &str,
            request: &cypher_proto::AnswerRequest,
        ) -> Result<(), NetError> {
            self.inner.answer(room, request).await
        }
        async fn state(
            &self,
            room: &str,
            request: &cypher_proto::StateRequest,
        ) -> Result<(), NetError> {
            self.inner.state(room, request).await
        }
        async fn ack(&self, room: &str, request: &AckRequest) -> Result<(), NetError> {
            *self.last_ack.lock().unwrap() = Some(request.clone());
            self.inner.ack(room, request).await
        }
    }

    let (hub2, alice2, bob2) = pair().await;
    hub2.lose_nudges(true);
    let last_ack = Arc::new(Mutex::new(None));
    bob2.core.bots.attach_network(Arc::new(LegacyEdge {
        inner: hub2.client("bob"),
        last_ack: last_ack.clone(),
    }));
    let inv2 = call(
        &alice2.core,
        cypher_rpc::methods::CREATE_BOT_INVITE,
        serde_json::json!({ "targetDeviceId": alice2.core.device_id, "botId": alice2.bot.id }),
    )
    .await;
    let code2 = inv2["code"].as_str().expect("code2").to_string();
    let conn2: BotConnection = serde_json::from_value(
        call(
            &bob2.core,
            cypher_rpc::methods::REDEEM_BOT_INVITE,
            serde_json::json!({ "targetDeviceId": bob2.core.device_id, "botId": bob2.bot.id, "code": code2 }),
        )
        .await,
    )
    .unwrap();
    bob2.core.bots.sync_network().await;
    let recorded = last_ack
        .lock()
        .unwrap()
        .clone()
        .expect("legacy edge received ack");
    assert_eq!(recorded.links, vec![conn2.id]);
    assert!(recorded.link_revs.is_empty());
}
