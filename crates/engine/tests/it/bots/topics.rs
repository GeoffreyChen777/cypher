//! A workspace chat in topics (docs/design/workspace-segments.md) against a
//! real engine, on recording Pi and native Claude harnesses: when a topic
//! closes (idle, size, `/topic`) and when it waits; the rollover's rows,
//! marker, post, moved plans and resume after a kill; sends forwarded from a
//! closed topic; the digest (frozen and per-turn); decisions; the close pass;
//! search across topics; the migration of a long chat; deletion.

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::mpsc;

use cypher_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionCommandStatus,
    SessionMessageEntry,
};
use cypher_engine::EngineCore;
use cypher_engine::bots::topics::TopicFault;
use cypher_harness::RunProfile;
use cypher_proto::{
    self as p, AgentEvent, Bot, BotSegment, BotThread, HarnessId, RunRequest, SegmentReason,
    SegmentState, SummaryState,
};
use cypher_rpc::RpcClient;

use support::{run_request, wait_for};

const H: i64 = 3_600_000;

/// What one run reached the harness with.
#[derive(Debug, Clone)]
struct Seen {
    chat: String,
    harness: HarnessId,
    prompt: String,
    system: Option<String>,
    tools: Vec<String>,
    resume: Option<String>,
    seed: Option<String>,
}

/// How a close pass's run behaves.
#[derive(Debug, Clone, Default)]
enum PassMode {
    /// Ends without finish_topic.
    #[default]
    Silent,
    /// Records a decision quoting `quote`, then finishes.
    Finish {
        title: String,
        summary: String,
        quote: Option<String>,
    },
}

type Held = Arc<Mutex<Vec<mpsc::UnboundedSender<AgentEvent>>>>;

struct Rig {
    core: EngineCore,
    client: Arc<OnceLock<RpcClient>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    held: Held,
    pass: Arc<Mutex<PassMode>>,
    data: PathBuf,
    _dir: Option<tempfile::TempDir>,
}

fn harness(
    id: HarnessId,
    seen: Arc<Mutex<Vec<Seen>>>,
    held: Held,
    pass: Arc<Mutex<PassMode>>,
    client: Arc<OnceLock<RpcClient>>,
) -> support::TestHarness {
    support::TestHarness::new(id, "Topics", move |request: RunRequest, controls| {
        if controls.host.one_shot || request.prompt.contains("concise 3-5 word title") {
            let text = match request.model.as_deref() {
                Some("provider/small-title") => "Small Model Title",
                _ => "Title",
            };
            return support::reply(id, &request, "title", text);
        }
        let chat = controls.host.chat_id.clone().unwrap_or_default();
        let (system, tools) = match &controls.host.profile {
            RunProfile::Bot(bot) => (Some(bot.system_prompt.clone()), bot.tools.clone()),
            _ => (None, Vec::new()),
        };
        seen.lock().unwrap().push(Seen {
            chat: chat.clone(),
            harness: id,
            prompt: request.prompt.clone(),
            system,
            tools: tools.clone(),
            resume: request.resume.clone(),
            seed: controls.host.permission_seed.clone(),
        });
        let session = format!("s-{chat}");
        let started = support::session_started(id, "m", &request.cwd, &session, "a-1");
        if tools.iter().any(|t| t == "finish_topic") {
            let mode = pass.lock().unwrap().clone();
            let rpc = client.clone();
            let session2 = session.clone();
            let calls = futures::stream::once(async move {
                if let PassMode::Finish {
                    title,
                    summary,
                    quote,
                } = mode
                {
                    let client = rpc.get().expect("client");
                    if let Some(quote) = quote {
                        bot_tool(
                            client,
                            &chat,
                            "record_decision",
                            serde_json::json!({ "decision": "Merge when green", "quote": quote }),
                        )
                        .await;
                    }
                    bot_tool(
                        client,
                        &chat,
                        "finish_topic",
                        serde_json::json!({ "title": title, "summary": summary }),
                    )
                    .await;
                }
                futures::stream::iter([support::text("Done."), support::done(&session2)].map(Ok))
            })
            .flatten();
            return Ok(futures::stream::iter([Ok(started)]).chain(calls).boxed());
        }
        if request.prompt.ends_with("[hold]") {
            let (tx, rx) = mpsc::unbounded_channel();
            tx.send(started).unwrap();
            tx.send(support::text("working")).unwrap();
            held.lock().unwrap().push(tx);
            return Ok(support::channel_stream(rx));
        }
        support::script(vec![started, support::text("ok"), support::done(&session)])
    })
    .steering()
}

async fn bot_tool(client: &RpcClient, chat: &str, tool: &str, args: serde_json::Value) -> String {
    let reply = client
        .call(
            cypher_rpc::methods::BOT_TOOL,
            serde_json::json!({ "chatId": chat, "tool": tool, "args": args }),
        )
        .await
        .unwrap_or_else(|e| panic!("{tool}: {e}"));
    reply["text"].as_str().unwrap_or_default().to_string()
}

impl Rig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap().join("data");
        let mut rig = Self::at(&data);
        rig._dir = Some(dir);
        rig
    }

    fn at(data: &Path) -> Self {
        std::fs::create_dir_all(data).unwrap();
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let held: Held = Arc::default();
        let pass: Arc<Mutex<PassMode>> = Arc::default();
        let client: Arc<OnceLock<RpcClient>> = Arc::default();
        // The runs reach their tools as a Runtime does: through the agent
        // socket's service, which answers only what an agent may ask.
        let agent: Arc<OnceLock<RpcClient>> = Arc::default();
        let core = support::assemble_with(
            data,
            HarnessId::Pi,
            vec![
                Arc::new(harness(
                    HarnessId::Pi,
                    seen.clone(),
                    held.clone(),
                    pass.clone(),
                    agent.clone(),
                )) as Arc<dyn cypher_harness::Harness>,
                Arc::new(harness(
                    HarnessId::ClaudeCode,
                    seen.clone(),
                    held.clone(),
                    pass.clone(),
                    agent.clone(),
                )),
            ],
        );
        let _ = client.set(cypher_rpc::memory_client(core.rpc_service()));
        let _ = agent.set(cypher_rpc::memory_client(core.agent_rpc_service()));
        Self {
            core,
            client,
            seen,
            held,
            pass,
            data: data.to_path_buf(),
            _dir: None,
        }
    }

    fn client(&self) -> &RpcClient {
        self.client.get().unwrap()
    }

    /// Restart the engine on the same data dir.
    async fn restart(self) -> Self {
        let Rig {
            core, data, _dir, ..
        } = self;
        core.shutdown().await;
        drop(core);
        let mut rig = Self::at(&data);
        rig._dir = _dir;
        rig
    }

    async fn create_bot(&self, claude: bool) -> Bot {
        let value = self
            .client()
            .call(
                cypher_rpc::methods::CREATE_BOT,
                serde_json::json!({
                    "targetDeviceId": self.core.device_id,
                    "name": "Release desk",
                    "model": if claude { "claude-opus-5-5" } else { "openai/gpt-5" },
                }),
            )
            .await
            .expect("CreateBot");
        let bot: Bot = serde_json::from_value(value).unwrap();
        if claude {
            let mut config = self
                .core
                .workspace
                .chat(&bot.chat_id)
                .unwrap()
                .unwrap()
                .config
                .unwrap();
            config.harness = HarnessId::ClaudeCode;
            self.core
                .workspace
                .set_chat_config(&bot.chat_id, &config)
                .unwrap();
            self.core
                .workspace
                .set_chat_runtime(&bot.chat_id, p::CLAUDE_SDK_RUNTIME)
                .unwrap();
        }
        bot
    }

    fn bot(&self, id: &str) -> Bot {
        self.core.workspace.bot(id).unwrap().unwrap()
    }

    fn set_idle_minutes(&self, bot_id: &str, minutes: u32) {
        self.core
            .workspace
            .update_bot(
                bot_id,
                &cypher_doc::BotUpdate {
                    topics: Some(p::TopicSettings {
                        idle_minutes: minutes,
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    fn rows(&self, bot: &str) -> Vec<BotSegment> {
        let mut rows: Vec<BotSegment> = self
            .core
            .workspace
            .read_bot_records()
            .segments
            .into_iter()
            .filter(|s| s.bot_id == bot)
            .collect();
        rows.sort_by_key(|s| s.seq);
        rows
    }

    fn request(&self, chat: &str, prompt: &str) -> RunRequest {
        let row = self.core.workspace.chat(chat).unwrap().unwrap();
        let config = row.config.unwrap();
        RunRequest {
            harness: Some(config.harness),
            model: config.model,
            cwd: row.cwd.unwrap(),
            ..run_request(prompt)
        }
    }

    /// Send a person's message to `chat` and wait for its answer.
    async fn say(&self, chat: &str, prompt: &str) {
        let before = self.answers(chat);
        self.send(chat, prompt, &format!("m-{}", uuid()));
        wait_for(|| self.answers(chat) > before, "the answer").await;
        // The turn settled (its status flips after the answer lands), and
        // its command too.
        wait_for(
            || {
                support::status(&self.core, chat) != Some(cypher_proto::SessionStatus::Working)
                    && support::command_statuses(&self.core, chat)
                        .iter()
                        .all(|(_, s, _)| *s != SessionCommandStatus::Pending)
            },
            "the turn settles",
        )
        .await;
    }

    fn send(&self, chat: &str, prompt: &str, id: &str) -> String {
        self.core
            .doc_host
            .queue_command(
                chat,
                SessionCommandPayload::Run {
                    request: self.request(chat, prompt),
                    message_id: id.into(),
                    agent_prompt: None,
                },
            )
            .expect("queue")
    }

    /// Complete answers (posts aside).
    fn answers(&self, chat: &str) -> usize {
        support::entries(&self.core, chat)
            .iter()
            .filter(|e| {
                e.role == MessageRole::Assistant
                    && e.status == Some(MessageStatus::Complete)
                    && !e
                        .parts
                        .iter()
                        .any(|p| matches!(p, MessagePart::Post { .. }))
            })
            .count()
    }

    fn seen_in(&self, chat: &str) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.chat == chat)
            .cloned()
            .collect()
    }

    async fn tick(&self, now: i64) {
        self.core.bots.topics_tick_at(now).await;
    }

    /// Four owner messages: a day worth its own topic.
    async fn a_day(&self, chat: &str) {
        for n in 0..4 {
            self.say(chat, &format!("question {n}")).await;
        }
    }

    fn release_held(&self) {
        for tx in self.held.lock().unwrap().drain(..) {
            let _ = tx.send(support::done("s-held"));
        }
    }

    async fn mutate(&self, op: serde_json::Value) -> Result<serde_json::Value, String> {
        self.client()
            .call(cypher_rpc::methods::MUTATE, op)
            .await
            .map_err(|e| e.to_string())
    }
}

fn uuid() -> String {
    format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

fn now() -> i64 {
    p::now_ms()
}

/// A complete one-text entry, written now.
fn entry(id: &str, role: MessageRole, text: &str) -> SessionMessageEntry {
    SessionMessageEntry {
        created_at: now(),
        completed_at: Some(now()),
        ..support::message_entry(id, role, text, "dev", Some(MessageStatus::Complete))
    }
}

fn assert_rolled(rig: &Rig, bot: &Bot, reason: SegmentReason) -> (String, String) {
    let moved = rig.bot(&bot.id);
    assert_ne!(moved.chat_id, bot.chat_id, "Bot.chatId moved");
    let rows = rig.rows(&bot.id);
    let old = rows.iter().find(|s| s.id == bot.chat_id).expect("old row");
    let new = rows
        .iter()
        .find(|s| s.id == moved.chat_id)
        .expect("new row");
    assert_eq!(old.state, SegmentState::Closed);
    assert_eq!(old.next.as_deref(), Some(moved.chat_id.as_str()));
    assert!(old.seal.is_some(), "sealed");
    assert!(old.owner_messages >= 1);
    assert_eq!(new.state, SegmentState::Open);
    assert_eq!(new.seq, old.seq + 1);
    assert_eq!(new.reason, reason);
    assert_eq!(new.prev.as_deref(), Some(bot.chat_id.as_str()));
    let old_chat = rig.core.workspace.chat(&bot.chat_id).unwrap().unwrap();
    assert_eq!(old_chat.bot.unwrap().thread, BotThread::Segment);
    let new_chat = rig.core.workspace.chat(&moved.chat_id).unwrap().unwrap();
    let marker = new_chat.bot.clone().unwrap();
    assert!(marker.is_owner_chat());
    assert_eq!(new_chat.harness_session_id, None, "a fresh session");
    let posts: Vec<SessionMessageEntry> = support::entries(&rig.core, &moved.chat_id)
        .into_iter()
        .filter(|e| e.id == p::topic_post_id(&moved.chat_id))
        .collect();
    assert_eq!(posts.len(), 1, "one topic post");
    assert!(matches!(
        &posts[0].parts[..],
        [MessagePart::Post { from: p::BotPost::Topic { segment_id, .. }, .. }] if *segment_id == moved.chat_id
    ));
    (bot.chat_id.clone(), moved.chat_id)
}

// ── when a topic closes ─────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_gap_starts_a_new_topic() {
    for claude in [false, true] {
        let rig = Rig::new().await;
        let bot = rig.create_bot(claude).await;
        assert_eq!(
            rig.rows(&bot.id).len(),
            1,
            "a new workspace has its first topic"
        );
        rig.a_day(&bot.chat_id).await;
        // An "allow for this chat" grant in the topic's Pi session.
        let session = rig.data.join(format!("{}.jsonl", bot.chat_id));
        std::fs::write(
            &session,
            serde_json::json!({"type": "custom", "customType": "cypher-permissions.grant",
                "data": {"id": "g1", "scope": "chat", "chatId": bot.chat_id, "capability": "read",
                    "paths": ["/tmp"], "approvedBy": "user", "createdAt": "2026-11-28T00:00:00Z"}})
            .to_string(),
        )
        .unwrap();
        rig.core.workspace.set_chat_harness_session(
            &bot.chat_id,
            session.to_str().unwrap(),
            rig.data.to_str().unwrap(),
        );
        // Parallel topics stay open by default (idle_minutes == 0): stepping
        // away for a week must not silently close or roll over the topic.
        rig.tick(now() + 7 * 24 * H).await;
        assert_eq!(
            rig.bot(&bot.id).chat_id,
            bot.chat_id,
            "default idle off: stays open after 7 days"
        );
        // Opting into an idle window (6 h) enables idle rollover.
        rig.set_idle_minutes(&bot.id, 360);
        rig.tick(now() + 5 * H).await;
        assert_eq!(rig.bot(&bot.id).chat_id, bot.chat_id, "5 h: not yet");
        rig.tick(now() + 7 * H).await;
        let (old, new) = assert_rolled(&rig, &bot, SegmentReason::Idle);
        // A close pass picks the closed topic up: the row records the pass
        // when it starts and keeps it. (This rig's pass ends without
        // finish_topic, so the row is Running only until the host settles
        // the pass and then Pending again, its retry 15 min away; waiting to
        // see it not Pending caught that window or timed out.)
        support::wait_until(
            "the close pass",
            || rig.rows(&bot.id).into_iter().find(|s| s.id == old),
            |row| row.as_ref().is_some_and(|s| s.pass.is_some()),
        )
        .await;
        // The pass ran on the workspace's runtime: a native Claude chat's
        // model id is Claude Code's, which Pi has no key for.
        let pass_ran = || {
            rig.seen
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.tools.iter().any(|t| t == "finish_topic"))
        };
        wait_for(pass_ran, "the close pass's run").await;
        let pass = rig
            .seen
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.tools.iter().any(|t| t == "finish_topic"))
            .cloned()
            .expect("the close pass ran");
        assert_eq!(
            pass.harness,
            if claude {
                HarnessId::ClaudeCode
            } else {
                HarnessId::Pi
            }
        );
        // The next message runs in the new topic on a fresh session.
        rig.say(&new, "back again").await;
        let runs = rig.seen_in(&new);
        let first = runs.last().unwrap();
        assert_eq!(
            first.harness,
            if claude {
                HarnessId::ClaudeCode
            } else {
                HarnessId::Pi
            }
        );
        assert_eq!(first.resume, None, "no resume id");
        let seed: serde_json::Value =
            serde_json::from_str(first.seed.as_deref().expect("the grants seed")).unwrap();
        assert_eq!(seed[0]["id"], "g1", "the chat's grants carried");
        let old_resumed = rig
            .seen_in(&old)
            .iter()
            .skip(1)
            .all(|s| s.resume.as_deref() == Some(format!("s-{old}").as_str()));
        assert!(old_resumed, "the old topic resumed its own session");
        let system = first.system.clone().unwrap();
        assert!(
            system.contains("This chat is split into topics."),
            "{system}"
        );
        // An idle rollover opens a fresh topic whose frozen digest lists a
        // lightweight single-line catalog (no verbose summary body, no retired
        // decision tools).
        assert!(
            system.contains(&format!(" · \"Title\" ({old})"))
                || system.contains(&format!(" ({old})")),
            "{system}"
        );
        assert!(
            !first.tools.iter().any(|t| t == "record_decision"),
            "retired record_decision must not be offered: {:?}",
            first.tools
        );
        assert!(
            !first.tools.iter().any(|t| t == "list_decisions"),
            "retired list_decisions must not be offered: {:?}",
            first.tools
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_short_day_is_not_its_own_topic() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.set_idle_minutes(&bot.id, 360);
    for n in 0..3 {
        rig.say(&bot.chat_id, &format!("status {n}")).await;
    }
    rig.tick(now() + 7 * H).await;
    assert_eq!(rig.bot(&bot.id).chat_id, bot.chat_id);
    assert_eq!(rig.rows(&bot.id).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_waits_for_runs_commands_and_questions() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.set_idle_minutes(&bot.id, 360);
    rig.a_day(&bot.chat_id).await;
    // A running turn.
    rig.send(&bot.chat_id, "this one [hold]", "m-hold");
    wait_for(
        || support::status(&rig.core, &bot.chat_id) == Some(cypher_proto::SessionStatus::Working),
        "the turn runs",
    )
    .await;
    wait_for(
        || !rig.held.lock().unwrap().is_empty(),
        "the harness holds it",
    )
    .await;
    rig.tick(now() + 7 * H).await;
    assert_eq!(rig.bot(&bot.id).chat_id, bot.chat_id, "a run holds it");
    rig.release_held();
    wait_for(
        || support::status(&rig.core, &bot.chat_id) != Some(cypher_proto::SessionStatus::Working),
        "the turn ends",
    )
    .await;
    // An open question.
    let handle = rig.core.doc_host.open(&bot.chat_id).unwrap();
    handle
        .doc()
        .push_message(&SessionMessageEntry {
            parts: vec![MessagePart::Input {
                id: "i1".into(),
                request_id: "q1".into(),
                questions: vec![],
                resolved: false,
                answers: None,
            }],
            ..entry("ask-1", MessageRole::Assistant, "Which one?")
        })
        .unwrap();
    rig.tick(now() + 7 * H).await;
    assert_eq!(rig.bot(&bot.id).chat_id, bot.chat_id, "a question holds it");
    handle.doc().resolve_input("q1").unwrap();
    // A pending command (a Run waiting for its upload).
    let mut request = rig.request(&bot.chat_id, "with a picture");
    request.pending_attachments = vec![cypher_proto::PendingAttachment {
        upload_id: "up-1".into(),
        file_name: "a.png".into(),
    }];
    rig.core
        .doc_host
        .queue_command(
            &bot.chat_id,
            SessionCommandPayload::Run {
                request,
                message_id: "m-pic".into(),
                agent_prompt: None,
            },
        )
        .unwrap();
    rig.tick(now() + 7 * H).await;
    assert_eq!(
        rig.bot(&bot.id).chat_id,
        bot.chat_id,
        "a pending command holds it"
    );
    rig.core
        .doc_host
        .fail_uploads(&bot.chat_id, &["up-1".into()], None)
        .unwrap();
    wait_for(
        || {
            support::command_statuses(&rig.core, &bot.chat_id)
                .iter()
                .all(|(_, s, _)| *s != SessionCommandStatus::Pending)
        },
        "the command settles",
    )
    .await;
    rig.tick(now() + 7 * H).await;
    assert_rolled(&rig, &bot, SegmentReason::Idle);
}

/// `len` characters that don't compress (a doc's size is its snapshot's).
fn noise(len: usize, seed: u64) -> String {
    let mut x = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (0..len)
        .map(|_| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let n = (x >> 33) % 62;
            (match n {
                0..=9 => b'0' + n as u8,
                10..=35 => b'a' + (n - 10) as u8,
                _ => b'A' + (n - 36) as u8,
            }) as char
        })
        .collect()
}

fn grow(rig: &Rig, chat: &str, bytes: usize) {
    let handle = rig.core.doc_host.open(chat).unwrap();
    let chunk = noise(256 * 1024, 7);
    for i in 0..bytes.div_ceil(chunk.len()) {
        handle
            .doc()
            .push_message(&SessionMessageEntry {
                created_at: 1,
                ..entry(
                    &format!("big-{i}-{}", uuid()),
                    MessageRole::Assistant,
                    &chunk,
                )
            })
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn soft_size_waits_for_a_quiet_quarter_hour() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.say(&bot.chat_id, "one").await;
    grow(&rig, &bot.chat_id, (p::SOFT_BYTES + 64 * 1024) as usize);
    rig.tick(now() + 10 * 60_000).await;
    assert_eq!(
        rig.bot(&bot.id).chat_id,
        bot.chat_id,
        "10 min quiet: not yet"
    );
    rig.tick(now() + 16 * 60_000).await;
    assert_rolled(&rig, &bot, SegmentReason::Size);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hard_size_rolls_at_turn_end() {
    let rig = Rig::new().await;
    // Only this test's own ticks look: an idle chat over the hard cap rolls
    // at once (`due`), so the host's own loop (woken by the `say`s settling)
    // looking between `grow` and the queued run would roll the topic before
    // the turn this test means to hold ever starts.
    rig.core.bots.hold_topics_host(true);
    let bot = rig.create_bot(false).await;
    rig.say(&bot.chat_id, "the plan for today").await;
    rig.say(&bot.chat_id, "and the next step").await;
    grow(&rig, &bot.chat_id, (p::HARD_BYTES + 64 * 1024) as usize);
    rig.send(&bot.chat_id, "the last one [hold]", "m-last");
    wait_for(
        || support::status(&rig.core, &bot.chat_id) == Some(cypher_proto::SessionStatus::Working),
        "the turn runs",
    )
    .await;
    wait_for(
        || !rig.held.lock().unwrap().is_empty(),
        "the harness holds it",
    )
    .await;
    rig.tick(now()).await;
    assert_eq!(rig.bot(&bot.id).chat_id, bot.chat_id, "never mid-turn");
    rig.release_held();
    wait_for(
        || support::status(&rig.core, &bot.chat_id) != Some(cypher_proto::SessionStatus::Working),
        "the turn ends",
    )
    .await;
    rig.tick(now()).await;
    let (_, new) = assert_rolled(&rig, &bot, SegmentReason::Size);
    rig.say(&new, "where were we?").await;
    let first = rig.seen_in(&new).last().unwrap().prompt.clone();
    assert!(first.contains("The end of the previous topic:"), "{first}");
    assert!(first.contains("and the next step"), "{first}");
    assert!(first.contains("the last one"), "{first}");
    assert!(first.ends_with("where were we?"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owner_topic_command() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    // Idle: at once, with its own one-line reply left in the old topic.
    rig.say(&bot.chat_id, "hello").await;
    rig.send(&bot.chat_id, "/topic", "m-topic-1");
    wait_for(|| rig.bot(&bot.id).chat_id != bot.chat_id, "the new topic").await;
    let (old, new) = assert_rolled(&rig, &bot, SegmentReason::Owner);
    let replies: Vec<String> = support::entries(&rig.core, &old)
        .iter()
        .flat_map(|e| e.parts.clone())
        .filter_map(|p| match p {
            MessagePart::Text { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert!(
        replies.iter().any(|t| t == "Started a new topic."),
        "{replies:?}"
    );
    // In a topic where nothing has been said yet: nothing to close.
    rig.send(&new, "/topic", "m-topic-0");
    wait_for(
        || {
            support::entries(&rig.core, &new).iter().any(|e| {
                e.parts.iter().any(|p| matches!(p, MessagePart::Text { text, .. } if text == "This topic is new: just write here."))
            })
        },
        "the reply",
    )
    .await;
    rig.tick(now()).await;
    assert_eq!(rig.bot(&bot.id).chat_id, new, "an empty topic stays open");
    assert_eq!(rig.rows(&bot.id).len(), 2, "no empty card");
    // During a question: refused.
    let handle = rig.core.doc_host.open(&new).unwrap();
    handle
        .doc()
        .push_message(&SessionMessageEntry {
            parts: vec![MessagePart::Input {
                id: "i1".into(),
                request_id: "q1".into(),
                questions: vec![],
                resolved: false,
                answers: None,
            }],
            ..entry("ask-1", MessageRole::Assistant, "Which?")
        })
        .unwrap();
    rig.send(&new, "/topic", "m-topic-2");
    wait_for(
        || {
            support::entries(&rig.core, &new).iter().any(|e| {
                e.parts.iter().any(|p| matches!(p, MessagePart::Text { text, .. } if text == "Answer or stop the open question first."))
            })
        },
        "the refusal",
    )
    .await;
    handle.doc().resolve_input("q1").unwrap();
    rig.tick(now()).await;
    assert_eq!(rig.bot(&bot.id).chat_id, new, "refused: nothing rolled");
    // During a run: after the turn, with the notice; the text after it is
    // the new topic's first message, the owner's words.
    rig.send(&new, "one more [hold]", "m-hold");
    wait_for(
        || support::status(&rig.core, &new) == Some(cypher_proto::SessionStatus::Working),
        "the turn runs",
    )
    .await;
    wait_for(
        || !rig.held.lock().unwrap().is_empty(),
        "the harness holds it",
    )
    .await;
    rig.core
        .doc_host
        .queue_command(
            &new,
            SessionCommandPayload::Steer {
                prompt: "/topic ship the release notes".into(),
                message_id: Some("m-topic-3".into()),
                agent_prompt: None,
            },
        )
        .unwrap();
    wait_for(
        || {
            rig.core
                .sessions
                .session_status(&new)
                .and_then(|s| s.notice)
                .is_some_and(|n| n.text == "New topic after this turn.")
        },
        "the notice",
    )
    .await;
    rig.tick(now()).await;
    assert_eq!(rig.bot(&bot.id).chat_id, new, "the run holds it");
    rig.release_held();
    wait_for(|| rig.bot(&bot.id).chat_id != new, "the next topic").await;
    let third = rig.bot(&bot.id).chat_id;
    wait_for(|| !rig.seen_in(&third).is_empty(), "the first message runs").await;
    let run = rig.seen_in(&third).last().unwrap().clone();
    assert!(
        run.prompt.ends_with("ship the release notes"),
        "{}",
        run.prompt
    );
    let commands = rig
        .core
        .doc_host
        .open(&third)
        .unwrap()
        .doc()
        .read_commands()
        .unwrap();
    let first = commands
        .iter()
        .find(|c| c.forwarded_from.is_some())
        .expect("forwarded");
    assert_eq!(first.author, None, "the owner's words");
    assert_eq!(first.forwarded_from.as_ref().unwrap().chat_id, new);
}

/// Regression for `owner_topic_command` timing out waiting for the reply on a
/// freshly rolled topic: rollover step 4 (`publish_new_topic`) moves
/// `Bot.chatId` to the new topic while its handle is still ephemeral, and step
/// 5 (`finish_promotion`) flips `ephemeral` to false. A command queued in that
/// window is skipped by `drain_commands` while ephemeral; `finish_promotion`
/// must kick a drain (and persist a snapshot) or that first send stays Pending
/// forever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_queued_before_topic_promotion_finishes_still_drains() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.set_idle_minutes(&bot.id, 360);
    rig.a_day(&bot.chat_id).await;
    // Stop rollover right after step 4: the new topic is published, still
    // ephemeral.
    rig.core
        .bots
        .set_topic_fault(Some(TopicFault::RolloverAfter(4)));
    rig.tick(now() + 7 * H).await;
    let new = rig.bot(&bot.id).chat_id;
    assert_ne!(new, bot.chat_id, "step 4 published the new topic");
    assert!(
        rig.core.doc_host.open(&new).unwrap().is_ephemeral(),
        "step 5 has not promoted the handle yet"
    );
    // Queue a command in the window between step 4 and step 5; while
    // ephemeral, a drain pass leaves it pending.
    rig.send(&new, "/topic", "m-between-4-and-5");
    rig.core.doc_host.drain_now(&new).await.unwrap();
    assert!(
        !support::entries(&rig.core, &new).iter().any(|e| {
            e.parts.iter().any(|p| {
                matches!(p, MessagePart::Text { text, .. } if text == "This topic is new: just write here.")
            })
        }),
        "skipped while still ephemeral"
    );
    // Step 5 finishes promotion; the already-queued command drains without
    // needing any later write to wake the doc.
    rig.core.bots.set_topic_fault(None);
    rig.tick(now() + 7 * H).await;
    wait_for(
        || {
            support::entries(&rig.core, &new).iter().any(|e| {
                e.parts.iter().any(|p| {
                    matches!(p, MessagePart::Text { text, .. } if text == "This topic is new: just write here.")
                })
            })
        },
        "the reply after finish_promotion",
    )
    .await;
}

// ── a closed topic ──────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sends_to_a_closed_topic_are_forwarded() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.set_idle_minutes(&bot.id, 360);
    rig.a_day(&bot.chat_id).await;
    rig.tick(now() + 7 * H).await;
    let (old, new) = assert_rolled(&rig, &bot, SegmentReason::Idle);
    let sealed = support::entries(&rig.core, &old).len();
    // A person's Run and Steer move; they run in the current topic.
    let run = rig.send(&old, "late from the phone", "m-late");
    let steer_id = rig
        .core
        .doc_host
        .queue_command(
            &old,
            SessionCommandPayload::Steer {
                prompt: "and one more".into(),
                message_id: Some("m-steer".into()),
                agent_prompt: None,
            },
        )
        .unwrap();
    // An agent's is refused; an answer too; a Stop has nothing to stop.
    let agent = rig
        .core
        .doc_host
        .queue_agent_command(
            &old,
            SessionCommandPayload::Run {
                request: rig.request(&old, "from a plan"),
                message_id: "m-agent".into(),
                agent_prompt: None,
            },
            cypher_doc::command_author::PLAN,
        )
        .unwrap();
    let answer = rig
        .core
        .doc_host
        .queue_command(
            &old,
            SessionCommandPayload::RespondInput {
                request_id: "q-old".into(),
                answers: vec![],
            },
        )
        .unwrap();
    let stop = rig
        .core
        .doc_host
        .queue_command(&old, SessionCommandPayload::Interrupt {})
        .unwrap();
    // A `/topic` that raced the rollover: the new topic is there already.
    let again = rig.send(&old, "/topic", "m-again");
    let status = |id: &str| {
        support::command_statuses(&rig.core, &old)
            .into_iter()
            .find(|(c, _, _)| c == id)
            .map(|(_, s, r)| (s, r))
    };
    wait_for(
        || {
            [&run, &steer_id, &agent, &answer, &stop]
                .iter()
                .all(|id| status(id).is_some_and(|(s, _)| s != SessionCommandStatus::Pending))
        },
        "every command settles",
    )
    .await;
    assert_eq!(
        status(&run),
        Some((
            SessionCommandStatus::Applied,
            Some("Sent in the current topic".into())
        ))
    );
    assert_eq!(status(&steer_id).unwrap().0, SessionCommandStatus::Applied);
    assert_eq!(
        status(&agent),
        Some((
            SessionCommandStatus::Rejected,
            Some("This topic is closed.".into())
        ))
    );
    assert_eq!(
        status(&answer),
        Some((
            SessionCommandStatus::Rejected,
            Some("This question was already settled.".into())
        ))
    );
    assert_eq!(status(&stop).unwrap().0, SessionCommandStatus::Applied);
    wait_for(
        || status(&again).is_some_and(|(s, _)| s != SessionCommandStatus::Pending),
        "the late /topic settles",
    )
    .await;
    assert_eq!(
        status(&again),
        Some((
            SessionCommandStatus::Applied,
            Some("A new topic started already.".into())
        ))
    );
    assert_eq!(rig.bot(&bot.id).chat_id, new, "no second rollover");
    wait_for(
        || {
            let seen = rig.seen_in(&new);
            seen.iter()
                .any(|s| s.prompt.ends_with("late from the phone"))
                && seen.iter().any(|s| s.prompt.ends_with("and one more"))
        },
        "both run in the current topic",
    )
    .await;
    let forwarded: Vec<_> = rig
        .core
        .doc_host
        .open(&new)
        .unwrap()
        .doc()
        .read_commands()
        .unwrap()
        .into_iter()
        .filter(|c| c.forwarded_from.as_ref().is_some_and(|f| f.chat_id == old))
        .collect();
    assert_eq!(forwarded.len(), 2);
    assert!(forwarded.iter().all(|c| c.author.is_none()));
    assert!(forwarded.iter().any(|c| matches!(&c.payload, SessionCommandPayload::Run { message_id, .. } if message_id == "m-late")));
    // The closed topic's transcript didn't change: only its ledger did.
    assert_eq!(support::entries(&rig.core, &old).len(), sealed);
    assert!(
        rig.seen_in(&old)
            .iter()
            .all(|s| !s.prompt.contains("late from the phone"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_topic_is_sealed() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.set_idle_minutes(&bot.id, 360);
    rig.a_day(&bot.chat_id).await;
    rig.tick(now() + 7 * H).await;
    let (old, _) = assert_rolled(&rig, &bot, SegmentReason::Idle);
    let row = rig.rows(&bot.id).into_iter().find(|s| s.id == old).unwrap();
    let seal = row.seal.unwrap();
    assert_eq!(
        seal.version,
        rig.core.doc_host.doc_version(&old).unwrap(),
        "nothing since"
    );
    assert_eq!(seal.checkpoint_seq, None, "no Edge here: no checkpoint");
    assert!(seal.bytes > 0 && row.entries > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_plans_move_with_the_current_topic() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    let mut capabilities = bot.capabilities;
    capabilities.coordinate = true;
    rig.core
        .workspace
        .update_bot(
            &bot.id,
            &cypher_doc::BotUpdate {
                capabilities: Some(capabilities),
                ..Default::default()
            },
        )
        .unwrap();
    rig.a_day(&bot.chat_id).await;
    let long = "y".repeat(5_000);
    let proposed = bot_tool(
        rig.client(),
        &bot.chat_id,
        "propose_plan",
        serde_json::json!({ "title": "Ship 0.4.11", "steps": [{ "title": "Notes", "detail": long }] }),
    )
    .await;
    assert!(
        proposed.contains("waiting for your owner's approval"),
        "{proposed}"
    );
    let work = rig.core.workspace.read_bot_records().work[0].clone();
    // Even with opt-in idle auto-archive enabled, a topic with a live plan is
    // exempt from idle closure.
    rig.set_idle_minutes(&bot.id, 360);
    rig.tick(now() + 7 * H).await;
    assert_eq!(
        rig.bot(&bot.id).chat_id,
        bot.chat_id,
        "a topic with a live plan is exempt from idle auto-archive"
    );
    // An explicit `/topic` rollover still moves the live plan and its body.
    rig.send(&bot.chat_id, "/topic", "m-topic-live-plan");
    wait_for(
        || rig.bot(&bot.id).chat_id != bot.chat_id,
        "explicit /topic rollover moves the live plan",
    )
    .await;
    let (old, new) = assert_rolled(&rig, &bot, SegmentReason::Owner);
    let moved: p::BotWork = rig
        .core
        .workspace
        .record(p::KIND_BOT_WORK, &work.id)
        .unwrap();
    assert_eq!(moved.chat_id, new, "the plan's chat moved");
    let bodies = rig
        .core
        .doc_host
        .open(&new)
        .unwrap()
        .doc()
        .plan_body(&work.id);
    assert!(bodies.and_then(|b| b.plan).is_some(), "its body copied");
    let version = rig.core.doc_host.doc_version(&old).unwrap();
    let seal = rig
        .rows(&bot.id)
        .into_iter()
        .find(|s| s.id == old)
        .unwrap()
        .seal
        .unwrap();
    assert_eq!(version, seal.version, "the closed doc stays at its seal");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rollover_resumes_after_a_kill() {
    for step in 2..=7u8 {
        let rig = Rig::new().await;
        let bot = rig.create_bot(false).await;
        rig.set_idle_minutes(&bot.id, 360);
        rig.a_day(&bot.chat_id).await;
        rig.core
            .bots
            .set_topic_fault(Some(TopicFault::RolloverAfter(step)));
        rig.tick(now() + 7 * H).await;
        let rig = rig.restart().await;
        rig.tick(now() + 7 * H).await;
        let (_, new) = assert_rolled(&rig, &bot, SegmentReason::Idle);
        let rows = rig.rows(&bot.id);
        assert_eq!(rows.len(), 2, "step {step}: {rows:?}");
        let topics: Vec<_> = rig
            .core
            .workspace
            .read_chats()
            .unwrap()
            .into_iter()
            .filter(|c| c.memory.is_none() && c.bot.as_ref().is_some_and(|m| m.bot_id == bot.id))
            .collect();
        assert_eq!(topics.len(), 2, "step {step}: one new chat");
        // The new topic takes messages.
        rig.say(&new, "after the restart").await;
        rig.core.shutdown().await;
    }
}

// ── the digest and decisions ────────────────────────────────────────────────

/// Close `bot`'s current topic after a day, the close pass summarizing it.
async fn close_a_topic(rig: &Rig, bot: &Bot, title: &str, quote: Option<&str>) -> String {
    rig.set_idle_minutes(&bot.id, 360);
    let chat = rig.bot(&bot.id).chat_id;
    rig.a_day(&chat).await;
    if let Some(quote) = quote {
        rig.say(&chat, quote).await;
    }
    *rig.pass.lock().unwrap() = PassMode::Finish {
        title: title.into(),
        summary: format!("{title}: what was done and what is open."),
        quote: quote.map(str::to_owned),
    };
    rig.tick(now() + 7 * H).await;
    let new = rig.bot(&bot.id).chat_id;
    assert_ne!(new, chat);
    wait_for(
        || {
            rig.rows(&bot.id)
                .iter()
                .any(|s| s.id == chat && s.summary_state == SummaryState::Done)
        },
        "the close pass's summary",
    )
    .await;
    // `finish_topic` writes the topic's row, then names its chat.
    support::wait_eq(
        "the closed topic's chat to take its title",
        || {
            rig.core
                .workspace
                .chat(&chat)
                .ok()
                .flatten()
                .and_then(|c| c.title)
        },
        Some(title.to_string()),
    )
    .await;
    new
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_digest_is_built_from_rows() {
    for claude in [false, true] {
        let rig = Rig::new().await;
        let bot = rig.create_bot(claude).await;
        let second =
            close_a_topic(&rig, &bot, "Release prep", Some("merge when checks pass")).await;
        // Summarized after the second topic opened: its first block says so.
        let third = {
            rig.a_day(&second).await;
            rig.tick(now() + 14 * H).await;
            rig.bot(&bot.id).chat_id
        };
        assert_ne!(third, second);
        rig.say(&third, "what's left?").await;
        let run = rig.seen_in(&third).last().unwrap().clone();
        let system = run.system.unwrap();
        assert!(system.contains("## Where things stand"), "{system}");
        assert!(system.contains("This is topic 3."), "{system}");
        assert!(system.contains("\"Release prep\""), "{system}");
        assert!(
            !system.contains("Decisions your owner made"),
            "retired decisions must not be injected into frozen digest: {system}"
        );
        assert!(
            !system.contains("Their words: \"merge when checks pass\""),
            "{system}"
        );
        assert_eq!(
            run.harness,
            if claude {
                HarnessId::ClaudeCode
            } else {
                HarnessId::Pi
            }
        );
        // GetTopicDigest answers what the agent started with.
        let digest = rig
            .client()
            .call(
                cypher_rpc::methods::GET_TOPIC_DIGEST,
                serde_json::json!({ "chatId": third }),
            )
            .await
            .unwrap();
        assert!(digest["text"].as_str().unwrap().contains("Release prep"));
        assert!(digest["builtAt"].is_i64());
    }
}

/// A plan session whose goal is blocked waits on the owner like a question
/// (docs/design/commands.md §14.5: the row's `asking`, its status idle):
/// the workspace chat's turn block lists it under Needs you as a blocked
/// goal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_goal_in_a_plan_session_needs_the_owner() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.mutate(serde_json::json!({ "op": "createChat", "chatId": "plan-s1", "deviceId": rig.core.device_id }))
        .await
        .unwrap();
    let now = now();
    let work = p::BotWork {
        steered: Vec::new(),
        id: "w-goal".into(),
        bot_id: bot.id.clone(),
        kind: p::WorkKind::Orchestrate,
        context_entry_id: None,
        worktree: None,
        title: "Import the CSVs".into(),
        instruction: "Import them".into(),
        summary: None,
        steps: vec![p::WorkStep {
            id: "1".into(),
            title: "Import".into(),
            project: None,
            detail: None,
            state: p::StepState::Running,
            sessions: vec!["plan-s1".into()],
            note: None,
            started_at: Some(now - 50_000),
            ended_at: None,
            session_choice: Default::default(),
        }],
        state: p::WorkState::Running,
        chat_id: bot.chat_id.clone(),
        tool_call_id: None,
        thread_chat_id: None,
        created_at: now - 60_000,
        started_at: Some(now - 50_000),
        ended_at: None,
        result: None,
        decision: None,
        stop_requested_at: None,
        notify: false,
        time_limit_minutes: None,
        time_added_minutes: None,
        warned_at: None,
        coordinator_choice: Default::default(),
        body_rev: None,
        result_rev: None,
        level: None,
        proposed_level: None,
        level_quote: None,
        applied_level: None,
        last_seen_at: None,
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_WORK,
            &work.id,
            &work,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    let goal: p::ChatGoal = serde_json::from_value(serde_json::json!({
        "id": "g1", "objective": "Import the CSVs", "status": "blocked",
        "startedAt": now - 40_000, "updatedAt": now - 30_000,
        "stoppedReason": "the bucket needs a key",
    }))
    .unwrap();
    rig.core
        .doc_host
        .open("plan-s1")
        .unwrap()
        .doc()
        .set_goal(Some(&goal))
        .unwrap();
    // Boot recovery derives the ask from the doc, as after any restart.
    let rig = rig.restart().await;
    wait_for(
        || {
            rig.core.workspace.read_sessions().unwrap().iter().any(|s| {
                s.chat_id == "plan-s1" && s.asking.as_ref().is_some_and(|a| a.goal.is_some())
            })
        },
        "the plan session's row asks",
    )
    .await;
    rig.say(&bot.chat_id, "what waits on me?").await;
    // The owner's own turn: the host may post a plan notice into the bot
    // chat as a turn of its own before or after it (the fixture's running
    // plan has no thread yet, so the host starts and settles one).
    let prompt = rig
        .seen_in(&bot.chat_id)
        .into_iter()
        .rev()
        .find(|seen| seen.prompt.ends_with("what waits on me?"))
        .expect("the owner's turn")
        .prompt;
    assert!(
        prompt.contains("Needs you (1): a plan session's goal is blocked (in \"Import the CSVs\")"),
        "{prompt}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_turn_block_is_sent_only_when_it_changed() {
    let rig = Rig::new().await;
    // Hold the background topics loop so only explicit ticks run cleanup while
    // verifying legacy undoBotDecision does not broadcast into `[Workspace now]`.
    rig.core.bots.hold_topics_host(true);
    let bot = rig.create_bot(false).await;
    let second = close_a_topic(&rig, &bot, "Week one", None).await;
    // Seed a legacy botDecisions row directly to verify old undo RPC stays
    // compatible and does NOT broadcast into `[Workspace now]`.
    let legacy = p::BotDecision {
        id: "d-legacy-turn".into(),
        bot_id: bot.id.clone(),
        at: now(),
        recorded_at: now(),
        text: "Ship through a PR".into(),
        words: "ship through a PR".into(),
        source: p::DecisionSource::Agent,
        segment_id: second.clone(),
        chat_id: second.clone(),
        entry_id: None,
        supersedes: Vec::new(),
        superseded_by: None,
        edit: None,
        undo: None,
    };
    rig.core
        .workspace
        .put_record(
            p::KIND_BOT_DECISIONS,
            &legacy.id,
            &legacy,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    // Fresh idle-rolled topic starts quiet (no unrelated previous summary or
    // 24h ended work broadcast).
    rig.say(&second, "first").await;
    assert_eq!(rig.seen_in(&second).last().unwrap().prompt, "first");
    // Nothing changed: still no block.
    rig.say(&second, "second").await;
    assert_eq!(rig.seen_in(&second).last().unwrap().prompt, "second");
    // Editing/undoing a legacy decision does NOT broadcast into `[Workspace now]`.
    rig.mutate(
        serde_json::json!({ "op": "undoBotDecision", "decisionId": legacy.id, "undone": true }),
    )
    .await
    .unwrap();
    rig.say(&second, "third").await;
    assert_eq!(rig.seen_in(&second).last().unwrap().prompt, "third");

    // Updating `/workspace/MEMORY.md` while this topic is open triggers a
    // single incremental `[Workspace now]` notice on the next turn.
    let scope = p::MemoryScope::Workspace {
        bot_id: bot.id.clone(),
    };
    rig.core
        .memory
        .edit(
            scope,
            p::MemoryEdit::Write {
                path: p::MEMORY_INDEX.into(),
                text: "- Always run cargo fmt before committing.\n".into(),
            },
        )
        .await
        .unwrap();
    rig.say(&second, "fourth").await;
    let fourth = rig.seen_in(&second).last().unwrap().prompt.clone();
    assert!(fourth.starts_with("[Workspace now, "), "{fourth}");
    assert!(
        fourth.contains("Memory updated since this topic opened: /workspace/MEMORY.md"),
        "{fourth}"
    );
    assert!(
        fourth.contains("call memory view /workspace/MEMORY.md if relevant"),
        "{fourth}"
    );
    // Unchanged on the following turn: no duplicate notice.
    rig.say(&second, "fifth").await;
    assert_eq!(rig.seen_in(&second).last().unwrap().prompt, "fifth");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_decisions_rpc_compat_no_injection_and_silent_cleanup() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.core.bots.hold_topics_host(true);
    rig.set_idle_minutes(&bot.id, 360);
    let chat = bot.chat_id.clone();
    rig.say(&chat, "Option B, and pr 给 main 没问题合并").await;

    // Seed legacy botDecisions rows (active, superseded, undone) + one for a
    // remote-hosted workspace + one orphan for a deleted workspace.
    let seed = |id: &str, bot_id: &str, text: &str, extra: Option<(&str, bool)>| p::BotDecision {
        id: id.into(),
        bot_id: bot_id.into(),
        at: now(),
        recorded_at: now(),
        text: text.into(),
        words: "Option B".into(),
        source: p::DecisionSource::Agent,
        segment_id: chat.clone(),
        chat_id: chat.clone(),
        entry_id: None,
        supersedes: Vec::new(),
        superseded_by: extra.and_then(|(by, u)| (!u).then(|| by.into())),
        edit: None,
        undo: extra.and_then(|(_, u)| {
            u.then(|| p::DecisionUndo {
                undone: true,
                at: now(),
            })
        }),
    };
    let remote_bot_id = "bot-remote";
    let remote_bot_row = serde_json::json!({
        "id": remote_bot_id,
        "name": "Remote",
        "hostDeviceId": "other-device",
        "chatId": "remote-chat",
        "createdAt": now(),
    });
    rig.core
        .workspace
        .put_record(
            "bots",
            remote_bot_id,
            &remote_bot_row,
            cypher_engine::RecordFields::All,
        )
        .unwrap();
    for row in [
        seed("d-active", &bot.id, "Take option B", None),
        seed("d-old", &bot.id, "Old rule", Some(("d-active", false))),
        seed("d-undone", &bot.id, "Undone rule", Some(("", true))),
        seed("d-remote", remote_bot_id, "Remote rule", None),
        seed("d-orphan", "bot-deleted", "Orphan rule", None),
    ] {
        rig.core
            .workspace
            .put_record(
                p::KIND_BOT_DECISIONS,
                &row.id,
                &row,
                cypher_engine::RecordFields::All,
            )
            .unwrap();
    }

    // Legacy editBotDecision / undoBotDecision RPC remains deserialize-safe and
    // returns clean validation errors without crashing.
    assert!(
        rig.mutate(serde_json::json!({
            "op": "editBotDecision",
            "decisionId": "d-active",
            "text": " "
        }))
        .await
        .is_err()
    );
    rig.mutate(serde_json::json!({
        "op": "editBotDecision",
        "decisionId": "d-active",
        "text": "Option B, always"
    }))
    .await
    .unwrap();
    rig.mutate(serde_json::json!({
        "op": "undoBotDecision",
        "decisionId": "d-active",
        "undone": true
    }))
    .await
    .unwrap();
    rig.mutate(serde_json::json!({
        "op": "undoBotDecision",
        "decisionId": "d-active",
        "undone": false
    }))
    .await
    .unwrap();
    assert!(
        rig.mutate(serde_json::json!({
            "op": "undoBotDecision",
            "decisionId": "d-does-not-exist",
            "undone": true
        }))
        .await
        .is_err()
    );

    // Host tick rolls over the topic AND silently clears all legacy
    // botDecisions for hosted workspaces (+ orphan rows of deleted workspaces),
    // while leaving remote-hosted workspaces untouched.
    rig.a_day(&chat).await;
    rig.tick(now() + 7 * H).await;
    let next = rig.bot(&bot.id).chat_id;
    assert_ne!(next, chat);

    let left = rig.core.workspace.read_bot_records().decisions;
    assert!(
        left.iter().all(|d| d.bot_id != bot.id),
        "all legacy decisions of hosted workspace must be silently cleared: {left:?}"
    );
    assert!(
        left.iter().all(|d| d.bot_id != "bot-deleted"),
        "orphan decisions of deleted workspaces must be swept: {left:?}"
    );
    assert_eq!(
        left.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
        vec!["d-remote"],
        "decisions belonging to another host must not be touched"
    );

    // Second tick is an idempotent no-op.
    rig.tick(now() + 8 * H).await;
    let after_second = rig.core.workspace.read_bot_records().decisions;
    assert_eq!(
        after_second
            .iter()
            .map(|d| d.id.as_str())
            .collect::<Vec<_>>(),
        vec!["d-remote"]
    );

    // New topic frozen digest & system prompt contain zero retired decisions.
    rig.say(&next, "hi").await;
    let system = rig.seen_in(&next).last().unwrap().system.clone().unwrap();
    let digest = rig
        .client()
        .call(
            cypher_rpc::methods::GET_TOPIC_DIGEST,
            serde_json::json!({ "chatId": next }),
        )
        .await
        .unwrap();
    assert!(!system.contains("Option B, always"), "{digest}\n{system}");
    assert!(
        !system.contains("Decisions your owner made"),
        "{digest}\n{system}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_close_pass_summarizes_without_recording_decisions() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    let chat = bot.chat_id.clone();
    close_a_topic(&rig, &bot, "Phone sends stuck grey", None).await;
    let row = rig
        .rows(&bot.id)
        .into_iter()
        .find(|s| s.id == chat)
        .unwrap();
    assert_eq!(row.title.as_deref(), Some("Phone sends stuck grey"));
    assert!(row.summary.unwrap().contains("what is open"));
    assert_eq!(
        rig.core
            .workspace
            .chat(&chat)
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Phone sends stuck grey")
    );
    assert!(
        rig.core
            .workspace
            .read_bot_records()
            .decisions
            .iter()
            .all(|d| d.bot_id != bot.id),
        "close pass must not create botDecisions"
    );
    // The pass's own request named the topic; its tools are only read_history and finish_topic.
    let pass = rig
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.tools.iter().any(|t| t == "finish_topic"))
        .cloned()
        .unwrap();
    assert_eq!(pass.tools, ["read_history", "finish_topic"]);
    assert!(
        pass.prompt.contains(&format!("session_id {chat}")),
        "{}",
        pass.prompt
    );
    assert!(
        !pass.prompt.contains("Decisions already recorded")
            && !pass.prompt.contains("No decision is recorded"),
        "{}",
        pass.prompt
    );
    // Three silent passes on an auto-titled topic: the engine's fallback
    // keeps the existing title instead of overwriting it with raw message 0.
    let second = rig.bot(&bot.id).chat_id;
    *rig.pass.lock().unwrap() = PassMode::Silent;
    rig.a_day(&second).await;
    wait_for(
        || {
            rig.rows(&bot.id)
                .into_iter()
                .find(|s| s.id == second)
                .and_then(|s| s.title)
                .as_deref()
                == Some("Title")
        },
        "second topic auto-titled before close",
    )
    .await;
    // The second topic opened at the first tick's (injected) time.
    rig.tick(now() + 14 * H).await;
    assert_ne!(rig.bot(&bot.id).chat_id, second);
    let state = |rig: &Rig| {
        rig.rows(&bot.id)
            .into_iter()
            .find(|s| s.id == second)
            .unwrap()
    };
    for attempt in 1..=3u32 {
        wait_for(
            || {
                let row = state(&rig);
                row.summary_state == SummaryState::Fallback
                    || (row.summary_state == SummaryState::Pending
                        && row.pass.as_ref().is_some_and(|p| p.attempts == attempt))
            },
            "a failed pass",
        )
        .await;
        rig.tick(now() + (14 + i64::from(attempt)) * H).await;
    }
    wait_for(
        || state(&rig).summary_state == SummaryState::Fallback,
        "the fallback",
    )
    .await;
    let row = state(&rig);
    assert_eq!(row.title.as_deref(), Some("Title"));
    assert!(row.summary.unwrap().contains("messages,"));
    // "Summarize again".
    rig.mutate(serde_json::json!({ "op": "retryBotTopicSummary", "segmentId": second }))
        .await
        .unwrap();
    assert!(matches!(
        state(&rig).summary_state,
        SummaryState::Pending | SummaryState::Running
    ));

    // When a closed topic had NO title yet, fallback derives it from the first
    // owner message.
    let third = rig.bot(&bot.id).chat_id;
    let settled_before = rig.core.sessions.titles().unwrap().settled_calls();
    rig.a_day(&third).await;
    wait_for(
        || rig.core.sessions.titles().unwrap().settled_calls() >= settled_before + 8,
        "all titling calls for third topic settled",
    )
    .await;
    let mut clear = serde_json::Map::new();
    clear.insert("title".into(), serde_json::Value::Null);
    rig.core
        .workspace
        .update_record(p::KIND_BOT_SEGMENTS, &third, clear)
        .unwrap();
    rig.tick(now() + 28 * H).await;
    assert_ne!(rig.bot(&bot.id).chat_id, third);
    let state_third = |rig: &Rig| {
        rig.rows(&bot.id)
            .into_iter()
            .find(|s| s.id == third)
            .unwrap()
    };
    for attempt in 1..=3u32 {
        wait_for(
            || {
                let row = state_third(&rig);
                row.summary_state == SummaryState::Fallback
                    || (row.summary_state == SummaryState::Pending
                        && row.pass.as_ref().is_some_and(|p| p.attempts == attempt))
            },
            "a failed pass for third",
        )
        .await;
        rig.tick(now() + (28 + i64::from(attempt)) * H).await;
    }
    wait_for(
        || state_third(&rig).summary_state == SummaryState::Fallback,
        "the third fallback",
    )
    .await;
    assert_eq!(state_third(&rig).title.as_deref(), Some("question 0"));
}

/// A failed close pass settles its topic in one read-check-write. A
/// `finish_topic` that lands between the failure's read of the row and its
/// write (injected through the test hook) keeps its title and summary, and
/// the topic stays done: the failure never writes back what it read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_pass_leaves_a_summary_that_landed_meanwhile() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.set_idle_minutes(&bot.id, 360);
    let closed = rig.bot(&bot.id).chat_id;
    rig.a_day(&closed).await;
    *rig.pass.lock().unwrap() = PassMode::Silent;
    let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (ws, hook_fired) = (rig.core.workspace.clone(), fired.clone());
    rig.core
        .bots
        .set_topic_pass_failed_hook(Some(Arc::new(move |id: &str| {
            // What the pass's `finish_topic` writes.
            let fields = serde_json::json!({
                "title": "LANDED-TITLE",
                "summary": "LANDED-SUMMARY",
                "summaryState": "done",
            });
            ws.update_record(
                p::KIND_BOT_SEGMENTS,
                id,
                fields.as_object().unwrap().clone(),
            )
            .unwrap();
            hook_fired.store(true, std::sync::atomic::Ordering::SeqCst);
        })));
    rig.tick(now() + 7 * H).await;
    assert_ne!(rig.bot(&bot.id).chat_id, closed, "the topic closed");
    let row = |rig: &Rig| {
        rig.rows(&bot.id)
            .into_iter()
            .find(|s| s.id == closed)
            .unwrap()
    };
    // The silent pass ends without finish_topic; a later tick settles it as
    // failed.
    support::wait_until_async(
        "the pass failed",
        || async {
            rig.tick(now() + 7 * H).await;
            (fired.load(std::sync::atomic::Ordering::SeqCst), row(&rig))
        },
        |(did_fire, _)| *did_fire,
    )
    .await;
    rig.core.bots.set_topic_pass_failed_hook(None);
    let row = row(&rig);
    assert_eq!(row.summary_state, SummaryState::Done, "{row:?}");
    assert_eq!(row.title.as_deref(), Some("LANDED-TITLE"));
    assert_eq!(row.summary.as_deref(), Some("LANDED-SUMMARY"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn search_reaches_every_topic() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.set_idle_minutes(&bot.id, 360);
    let first = bot.chat_id.clone();
    rig.say(&first, "the invoice rounding bug again").await;
    rig.a_day(&first).await;
    rig.tick(now() + 7 * H).await;
    let second = rig.bot(&bot.id).chat_id;
    rig.say(&second, "is the rounding fixed now?").await;
    rig.core.bots.index_now().await.unwrap();
    let reply = rig
        .client()
        .call(
            cypher_rpc::methods::SEARCH_WORKSPACE_HISTORY,
            serde_json::json!({ "botId": bot.id, "query": "rounding" }),
        )
        .await
        .unwrap();
    let hits = reply["hits"].as_array().unwrap();
    let segments: Vec<&str> = hits
        .iter()
        .map(|h| h["segmentId"].as_str().unwrap())
        .collect();
    assert!(
        segments.contains(&first.as_str()) && segments.contains(&second.as_str()),
        "{reply}"
    );
    let hit = hits.iter().find(|h| h["segmentId"] == first).unwrap();
    assert_eq!(hit["chatId"], first);
    assert_eq!(hit["seq"], 1);
    assert_eq!(hit["role"], "user");
    let excerpt = hit["excerpt"].as_str().unwrap();
    let [start, len] = [
        hit["matches"][0][0].as_u64().unwrap(),
        hit["matches"][0][1].as_u64().unwrap(),
    ];
    let units: Vec<u16> = excerpt.encode_utf16().collect();
    assert_eq!(
        String::from_utf16(&units[start as usize..(start + len) as usize]).unwrap(),
        "rounding"
    );
    // The agent's search_history labels the topics.
    let found = rig
        .client()
        .call(
            cypher_rpc::methods::MEMORY_TOOL,
            serde_json::json!({ "chatId": second, "tool": "search_history", "args": { "query": "rounding" } }),
        )
        .await
        .unwrap();
    let text = found["text"].as_str().unwrap();
    assert!(text.contains("Topic 1 · "), "{text}");
    // Untitled (no close pass yet): named once, by its number.
    assert!(!text.contains("\"Topic 1\""), "{text}");
    assert!(text.contains(&format!("(session_id {first})")), "{text}");
    assert!(text.contains("this topic"), "{text}");
    let read = rig
        .client()
        .call(
            cypher_rpc::methods::MEMORY_TOOL,
            serde_json::json!({ "chatId": second, "tool": "read_history", "args": { "session_id": first } }),
        )
        .await
        .unwrap();
    assert!(
        read["text"].as_str().unwrap().contains("invoice rounding"),
        "{read}"
    );
}

// ── migration ───────────────────────────────────────────────────────────────

/// Seed a legacy workspace chat over 14 days: daytime owner messages and
/// answers, posts at night, `per_day` owner messages a day; ≥ 1 MiB.
fn seed_legacy(rig: &Rig, chat: &str, days: i64, per_day: i64) -> Vec<String> {
    // About 1.3 MiB of answers in all, whatever the count.
    let filler_len = (1_400_000 / (days * per_day)) as usize;
    let handle = rig.core.doc_host.open(chat).unwrap();
    let start = now() - (days + 1) * 24 * H;
    let mut ids = Vec::new();
    for day in 0..days {
        for n in 0..per_day {
            let at = start + day * 24 * H + 8 * H + n * 6 * 60_000;
            let mut owner = entry(
                &format!("m-{day}-{n}"),
                MessageRole::User,
                &format!("day {day} question {n}"),
            );
            owner.created_at = at;
            owner.completed_at = None;
            let filler = noise(filler_len, (day * 1_000 + n) as u64);
            let mut answer = entry(&format!("a-{day}-{n}"), MessageRole::Assistant, &filler);
            answer.created_at = at + 1_000;
            answer.completed_at = Some(at + 2_000);
            handle.doc().push_message(&owner).unwrap();
            handle.doc().push_message(&answer).unwrap();
            ids.push(owner.id);
            ids.push(answer.id);
        }
        let mut post = entry(
            &format!("p-{day}"),
            MessageRole::Assistant,
            "nightly result",
        );
        post.created_at = start + day * 24 * H + 23 * H;
        post.completed_at = Some(post.created_at);
        handle.doc().push_message(&post).unwrap();
        ids.push(post.id);
    }
    ids
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migration_keeps_every_message() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    let x0 = bot.chat_id.clone();
    // A workspace from before topics: no row.
    rig.core.bots.hold_topics_host(true);
    rig.core
        .workspace
        .delete_records(p::KIND_BOT_SEGMENTS, std::slice::from_ref(&x0));
    let ids = seed_legacy(&rig, &x0, 14, 75);
    assert!(ids.len() >= 2_000);
    assert!(rig.core.doc_host.doc_bytes(&x0).unwrap() >= p::SOFT_BYTES);
    // The dry run writes nothing.
    let preview = rig
        .client()
        .call(
            cypher_rpc::methods::PREVIEW_TOPIC_CUT,
            serde_json::json!({ "botId": bot.id }),
        )
        .await
        .unwrap();
    assert_eq!(preview["ranges"].as_array().unwrap().len(), 14, "{preview}");
    assert!(rig.rows(&bot.id).is_empty());
    // A live plan proposed in it moves; a settled one stays.
    rig.tick(now()).await;
    let moved = rig.bot(&bot.id);
    assert_ne!(moved.chat_id, x0);
    let rows = rig.rows(&bot.id);
    let ranges: Vec<&BotSegment> = rows.iter().filter(|s| s.range.is_some()).collect();
    assert_eq!(ranges.len(), 14);
    assert!(ranges.iter().all(|r| r.chat_id == x0
        && r.state == SegmentState::Closed
        && r.reason == SegmentReason::Migration));
    assert_eq!(ranges[0].id, format!("{x0}:1"));
    let current = rows.iter().find(|s| s.id == moved.chat_id).unwrap();
    assert_eq!(current.seq, 15);
    assert_eq!(current.prev.as_deref(), Some(format!("{x0}:14").as_str()));
    // Their union is every entry, in order, once.
    let entries: Vec<String> = support::entries(&rig.core, &x0)
        .into_iter()
        .map(|e| e.id)
        .collect();
    let mut covered = Vec::new();
    for range in &ranges {
        let r = range.range.as_ref().unwrap();
        let from = entries.iter().position(|id| *id == r.from).unwrap();
        let to = entries.iter().position(|id| *id == r.to).unwrap();
        covered.extend(entries[from..=to].iter().cloned());
    }
    assert_eq!(covered, entries);
    assert_eq!(
        rig.core
            .workspace
            .chat(&x0)
            .unwrap()
            .unwrap()
            .bot
            .unwrap()
            .thread,
        BotThread::Segment
    );
    // A range reads alone, counted inside it.
    let read = rig
        .client()
        .call(
            cypher_rpc::methods::MEMORY_TOOL,
            serde_json::json!({ "chatId": moved.chat_id, "tool": "read_history",
                "args": { "session_id": format!("{x0}:3"), "from": 0, "limit": 2 } }),
        )
        .await
        .unwrap();
    let text = read["text"].as_str().unwrap();
    assert!(text.contains("day 2 question 0"), "{text}");
    assert!(!text.contains("day 3 question"), "{text}");
    // What the clients rely on (workspace-segments-clients.md §4 item 3):
    // the new topic's post names the new chat and the last range before it,
    let posts: Vec<SessionMessageEntry> = support::entries(&rig.core, &moved.chat_id)
        .into_iter()
        .filter(|e| e.id == p::topic_post_id(&moved.chat_id))
        .collect();
    let last_range = format!("{x0}:14");
    assert!(matches!(
        &posts[..],
        [SessionMessageEntry { parts, .. }] if matches!(&parts[..], [MessagePart::Post {
            from: p::BotPost::Topic { segment_id, prev_segment_id: Some(prev), reason: SegmentReason::Migration },
            ..
        }] if *segment_id == moved.chat_id && *prev == last_range)
    ));
    // a hit in the legacy doc names the range that holds its entry,
    rig.core.bots.index_now().await.unwrap();
    let reply = rig
        .client()
        .call(
            cypher_rpc::methods::SEARCH_WORKSPACE_HISTORY,
            serde_json::json!({ "botId": bot.id, "query": "question 7", "limit": 100 }),
        )
        .await
        .unwrap();
    let hits = reply["hits"].as_array().unwrap();
    assert!(hits.len() >= 14, "{reply}");
    for hit in hits {
        assert_eq!(hit["chatId"], x0.as_str(), "{hit}");
        let row = ranges
            .iter()
            .find(|r| hit["segmentId"] == r.id.as_str())
            .unwrap_or_else(|| panic!("a range's id: {hit}"));
        assert_eq!(hit["seq"], row.seq, "{hit}");
        let r = row.range.as_ref().unwrap();
        let at = |id: &str| entries.iter().position(|e| e == id).unwrap();
        let entry = at(hit["entryId"].as_str().unwrap());
        assert!((at(&r.from)..=at(&r.to)).contains(&entry), "{hit}");
    }
    // and a topic with no digest answers none, not an error.
    let digest = rig
        .client()
        .call(
            cypher_rpc::methods::GET_TOPIC_DIGEST,
            serde_json::json!({ "chatId": x0 }),
        )
        .await
        .unwrap();
    assert_eq!(digest, serde_json::json!({ "text": null }));
    // Undo.
    rig.mutate(serde_json::json!({ "op": "revertTopicMigration", "botId": bot.id }))
        .await
        .unwrap();
    assert_eq!(rig.bot(&bot.id).chat_id, x0);
    assert!(rig.rows(&bot.id).iter().all(|s| s.range.is_none()));
    assert!(
        rig.core
            .workspace
            .chat(&x0)
            .unwrap()
            .unwrap()
            .bot
            .unwrap()
            .is_owner_chat()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migration_is_idempotent() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.core.bots.hold_topics_host(true);
    rig.core
        .workspace
        .delete_records(p::KIND_BOT_SEGMENTS, std::slice::from_ref(&bot.chat_id));
    seed_legacy(&rig, &bot.chat_id, 4, 120);
    rig.tick(now()).await;
    assert!(
        rig.rows(&bot.id).iter().any(|s| s.range.is_some()),
        "migrated"
    );
    // The rows as the migration wrote them (close passes change their
    // summary state, nothing else).
    let cut = |rig: &Rig| -> Vec<String> {
        rig.rows(&bot.id)
            .into_iter()
            .map(|s| {
                format!(
                    "{} {} {:?} {:?} {:?}",
                    s.id, s.seq, s.state, s.range, s.seal
                )
            })
            .collect()
    };
    let rows = cut(&rig);
    let chats = rig
        .core
        .workspace
        .read_chats()
        .unwrap()
        .into_iter()
        .filter(|c| c.memory.is_none())
        .count();
    rig.tick(now()).await;
    rig.tick(now() + 60_000).await;
    assert_eq!(cut(&rig), rows, "nothing rewritten");
    let now_chats = rig
        .core
        .workspace
        .read_chats()
        .unwrap()
        .into_iter()
        .filter(|c| c.memory.is_none())
        .count();
    assert_eq!(now_chats, chats, "no chat made");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migration_resumes_after_a_kill() {
    let mut expected: Option<(usize, usize)> = None;
    for step in 2..=8u8 {
        let rig = Rig::new().await;
        let bot = rig.create_bot(false).await;
        rig.core.bots.hold_topics_host(true);
        rig.core
            .workspace
            .delete_records(p::KIND_BOT_SEGMENTS, std::slice::from_ref(&bot.chat_id));
        seed_legacy(&rig, &bot.chat_id, 4, 120);
        rig.core
            .bots
            .set_topic_fault(Some(TopicFault::MigrationAfter(step)));
        rig.tick(now()).await;
        if step <= 4 {
            assert_eq!(
                rig.bot(&bot.id).chat_id,
                bot.chat_id,
                "step {step}: stopped"
            );
        }
        let rig = rig.restart().await;
        rig.tick(now()).await;
        let moved = rig.bot(&bot.id);
        assert_ne!(moved.chat_id, bot.chat_id, "step {step}");
        let rows = rig.rows(&bot.id);
        let ranges = rows.iter().filter(|s| s.range.is_some()).count();
        let posts = support::entries(&rig.core, &moved.chat_id)
            .iter()
            .filter(|e| e.id.starts_with(p::TOPIC_POST_PREFIX))
            .count();
        assert_eq!(posts, 1, "step {step}");
        let shape = (ranges, rows.len());
        match expected {
            None => expected = Some(shape),
            Some(want) => assert_eq!(shape, want, "step {step}"),
        }
        rig.core.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_ticks_do_not_double_migrate() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    rig.core.bots.hold_topics_host(true);
    rig.core
        .workspace
        .delete_records(p::KIND_BOT_SEGMENTS, std::slice::from_ref(&bot.chat_id));
    seed_legacy(&rig, &bot.chat_id, 4, 120);

    // Two concurrent `topics_tick_at` calls must read the bot list *inside*
    // `topics.run`; otherwise the second tick holds a stale `bot.chat_id` and
    // re-migrates the legacy chat into a duplicate open topic row.
    tokio::join!(rig.tick(now()), rig.tick(now()));

    let moved = rig.bot(&bot.id);
    assert_ne!(moved.chat_id, bot.chat_id);
    let rows = rig.rows(&bot.id);
    let ranges = rows.iter().filter(|s| s.range.is_some()).count();
    let open = p::all_open_topics(&rows, &bot.id).len();
    assert_eq!((ranges, rows.len(), open), (4, 5, 1));
    rig.core.shutdown().await;
}

// ── deletion and the command ────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_the_workspace_takes_every_topic() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    close_a_topic(&rig, &bot, "One", Some("keep it short")).await;
    let topics: Vec<String> = rig
        .core
        .workspace
        .read_chats()
        .unwrap()
        .into_iter()
        .filter(|c| c.bot.as_ref().is_some_and(|m| m.bot_id == bot.id))
        .map(|c| c.id)
        .collect();
    assert!(topics.len() >= 2);
    rig.mutate(serde_json::json!({ "op": "deleteBot", "botId": bot.id }))
        .await
        .unwrap();
    let chats = rig.core.workspace.read_chats().unwrap();
    assert!(topics.iter().all(|id| !chats.iter().any(|c| &c.id == id)));
    let records = rig.core.workspace.read_bot_records();
    assert!(records.segments.iter().all(|s| s.bot_id != bot.id));
    assert!(records.decisions.iter().all(|d| d.bot_id != bot.id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn topic_is_offered_only_in_a_workspace_chat() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    async fn listing(rig: &Rig, chat: &str) -> serde_json::Value {
        rig.client()
            .call(
                cypher_rpc::methods::LIST_COMMANDS,
                serde_json::json!({ "harness": "pi", "table": 1, "chatId": chat }),
            )
            .await
            .unwrap()
    }
    let rows = listing(&rig, &bot.chat_id).await;
    let topic = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "topic")
        .unwrap();
    assert!(topic.get("unavailable").is_none(), "{topic}");
    assert_eq!(topic["run"], "engine");
    rig.mutate(serde_json::json!({ "op": "createChat", "chatId": "plain", "deviceId": rig.core.device_id }))
        .await
        .unwrap();
    let rows = listing(&rig, "plain").await;
    let topic = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "topic")
        .unwrap();
    assert_eq!(
        topic["unavailable"],
        "Starts a new topic in a workspace's own chat"
    );
    // Typed in a coding session anyway: the reason, nothing else.
    rig.core
        .workspace
        .set_chat_config(
            "plain",
            &cypher_proto::ChatConfig {
                harness: HarnessId::Pi,
                model: Some("m".into()),
                reasoning: None,
                model_options: Default::default(),
                sandbox: cypher_proto::SandboxLevel::WorkspaceWrite,
                computer_use: None,
            },
        )
        .unwrap();
    rig.core
        .workspace
        .set_chat_cwd("plain", rig.data.to_str().unwrap())
        .unwrap();
    rig.send("plain", "/topic", "m-plain");
    wait_for(
        || {
            support::entries(&rig.core, "plain").iter().any(|e| {
                e.parts.iter().any(|p| {
                    matches!(p, MessagePart::Text { text, .. }
                    if text == "/topic: Starts a new topic in a workspace's own chat")
                })
            })
        },
        "the reason",
    )
    .await;
    assert!(rig.seen_in("plain").is_empty());
    tokio::time::sleep(Duration::from_millis(10)).await;
}

/// Open workspace topics auto-title on the first owner prompt via the
/// configured title model (same pipeline as regular sessions), updating both
/// `BotSegment.title` and `Chat.title`, while skipping synthetic notice turns
/// (even when the owner's first message lands via routed steer on a parked
/// session) and preserving pre-titled topics.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_topic_auto_titles_with_title_model_and_skips_notices() {
    let rig = Rig::new().await;
    rig.core
        .title_settings
        .save(&p::TitleModelSettings {
            model: Some("provider/small-title".into()),
            ..Default::default()
        })
        .unwrap();

    let bot = rig.create_bot(false).await;
    // 1. Fresh topic: starts untitled, then auto-titles on the first owner prompt.
    let first_id = bot.chat_id.clone();
    assert_eq!(
        rig.rows(&bot.id)
            .into_iter()
            .find(|s| s.id == first_id)
            .unwrap()
            .title,
        None
    );
    rig.say(&first_id, "Investigate iOS panel animation stutter")
        .await;
    wait_for(
        || {
            rig.rows(&bot.id)
                .into_iter()
                .find(|s| s.id == first_id)
                .and_then(|s| s.title)
                .is_some()
        },
        "first topic auto-titled",
    )
    .await;
    let titled_seg = rig
        .rows(&bot.id)
        .into_iter()
        .find(|s| s.id == first_id)
        .unwrap();
    assert_eq!(titled_seg.title.as_deref(), Some("Small Model Title"));
    assert_eq!(
        rig.core
            .workspace
            .chat(&first_id)
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Small Model Title")
    );

    // 2. Parallel topic opened via OpenWorkspaceTopic: a synthetic notice turn
    //    must NOT steal the title; the owner's subsequent first message (routed
    //    into the parked session) auto-titles it cleanly.
    let opened = rig
        .core
        .bots
        .open_workspace_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: None,
            prompt: None,
            from_routine_id: None,
            model: None,
            thinking: None,
            fast: None,
        })
        .await
        .unwrap();
    let second_id = opened.chat_id;
    let before = rig.answers(&second_id);
    rig.core
        .doc_host
        .queue_agent_command(
            &second_id,
            SessionCommandPayload::Run {
                request: rig.request(&second_id, "[Routine \"Morning brief\" finished]"),
                message_id: format!("{}r-1", p::BOT_EVENT_PREFIX),
                agent_prompt: None,
            },
            cypher_doc::command_author::ROUTINE,
        )
        .unwrap();
    wait_for(
        || {
            rig.answers(&second_id) > before
                && support::status(&rig.core, &second_id) != Some(p::SessionStatus::Working)
        },
        "notice turn settled",
    )
    .await;
    assert_eq!(
        rig.rows(&bot.id)
            .into_iter()
            .find(|s| s.id == second_id)
            .unwrap()
            .title,
        None,
        "notice turn must not auto-title the topic"
    );

    // Owner sends their first real message onto the now-parked session.
    rig.say(&second_id, "Release Pi Runtime 1.10.0.7").await;
    wait_for(
        || {
            rig.rows(&bot.id)
                .into_iter()
                .find(|s| s.id == second_id)
                .and_then(|s| s.title)
                .is_some()
        },
        "second topic auto-titled after owner message",
    )
    .await;
    assert_eq!(
        rig.rows(&bot.id)
            .into_iter()
            .find(|s| s.id == second_id)
            .unwrap()
            .title
            .as_deref(),
        Some("Small Model Title")
    );
    assert_eq!(
        rig.core
            .workspace
            .chat(&second_id)
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Small Model Title")
    );

    // 3. Pre-titled topic (explicit title) is preserved when the owner writes.
    let pre = rig
        .core
        .bots
        .open_workspace_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: Some("Discuss: Morning brief".into()),
            prompt: None,
            from_routine_id: None,
            model: None,
            thinking: None,
            fast: None,
        })
        .await
        .unwrap();
    rig.say(&pre.chat_id, "Looks good, let's check the metrics")
        .await;
    assert_eq!(
        rig.rows(&bot.id)
            .into_iter()
            .find(|s| s.id == pre.chat_id)
            .unwrap()
            .title
            .as_deref(),
        Some("Discuss: Morning brief")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn memory_realtime_sync_and_turn1_local_recall_work_across_parallel_topics() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    let topic_1 = bot.chat_id.clone();

    // Seed Topic 1 with Chinese + English technical conversation.
    rig.say(
        &topic_1,
        "计费分支 cypher/billing-and-quotas 上热切 Org 的本地试玩配置已经调通，RegistryRoom 也会按 deviceId 踢掉重复连接。",
    )
    .await;

    // Seed a Memory subfile (non-MEMORY.md) in `/workspace`.
    let ws_scope = p::MemoryScope::Workspace {
        bot_id: bot.id.clone(),
    };
    rig.core
        .memory
        .edit(
            ws_scope,
            p::MemoryEdit::Write {
                path: "/linux-sigsegv.md".into(),
                text: "# Linux SIGSEGV\nbot_schedule integration test hits SIGSEGV under Linux userns sandbox.\n".into(),
            },
        )
        .await
        .unwrap();

    // Open a fresh parallel Topic 2 (Chinese query -> recalls Topic 1).
    let t2 = rig
        .core
        .bots
        .open_workspace_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: None,
            prompt: None,
            from_routine_id: None,
            model: None,
            thinking: None,
            fast: None,
        })
        .await
        .unwrap();
    let topic_2 = t2.chat_id;

    // Capture frozen digest before Turn 1 to prove Turn 1 recall never mutates system prompt.
    let frozen_before = rig
        .core
        .bots
        .topic_digest(&topic_2)
        .unwrap()
        .text
        .unwrap_or_default();

    rig.say(&topic_2, "上次计费分支热切 Org 的本地试玩配置怎么弄？")
        .await;
    let t2_turn1 = rig.seen_in(&topic_2).last().unwrap().clone();
    assert!(
        t2_turn1
            .prompt
            .contains("[Relevant recent context for this message]"),
        "expected Turn 1 Chinese recall: {}",
        t2_turn1.prompt
    );
    assert!(
        t2_turn1.prompt.contains(&format!("session_id {topic_1}")),
        "expected sibling topic_1 session_id: {}",
        t2_turn1.prompt
    );
    assert!(
        t2_turn1.prompt.chars().count() <= 6_000,
        "bounded prompt: {}",
        t2_turn1.prompt
    );
    let frozen_after = rig
        .core
        .bots
        .topic_digest(&topic_2)
        .unwrap()
        .text
        .unwrap_or_default();
    assert_eq!(
        frozen_before, frozen_after,
        "Turn 1 recall must not mutate the frozen digest / system prompt"
    );

    // Turn 2 with the same query must NOT repeat Turn 1 recall.
    rig.say(&topic_2, "上次计费分支热切 Org 的本地试玩配置怎么弄？")
        .await;
    let t2_turn2 = rig.seen_in(&topic_2).last().unwrap().clone();
    assert!(
        !t2_turn2
            .prompt
            .contains("[Relevant recent context for this message]"),
        "Turn 2 must never repeat recall: {}",
        t2_turn2.prompt
    );

    // Open Topic 3 (English query -> recalls Topic 1 + Memory subfile `/workspace/linux-sigsegv.md`).
    let t3 = rig
        .core
        .bots
        .open_workspace_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: None,
            prompt: None,
            from_routine_id: None,
            model: None,
            thinking: None,
            fast: None,
        })
        .await
        .unwrap();
    let topic_3 = t3.chat_id;
    rig.say(
        &topic_3,
        "Why is bot_schedule hitting SIGSEGV on Linux userns, and how does RegistryRoom deviceId eviction work?",
    )
    .await;
    let t3_turn1 = rig.seen_in(&topic_3).last().unwrap().clone();
    assert!(
        t3_turn1
            .prompt
            .contains("[Relevant recent context for this message]"),
        "expected Turn 1 English recall: {}",
        t3_turn1.prompt
    );
    assert!(
        t3_turn1.prompt.contains("/workspace/linux-sigsegv.md"),
        "expected Memory subfile hit: {}",
        t3_turn1.prompt
    );
    assert!(
        t3_turn1.prompt.contains(&format!("session_id {topic_1}")),
        "expected sibling topic_1 hit: {}",
        t3_turn1.prompt
    );
    // Recall block itself stays strictly within 1,500 chars.
    let recall_start = t3_turn1
        .prompt
        .find("[Relevant recent context for this message]")
        .unwrap();
    let recall_end = t3_turn1.prompt[recall_start..]
        .find("\n\nWhy is bot_schedule")
        .unwrap();
    assert!(
        t3_turn1.prompt[recall_start..recall_start + recall_end]
            .chars()
            .count()
            <= 1_500
    );

    // Open Topic 4 (unrelated topic -> zero recall injection).
    let t4 = rig
        .core
        .bots
        .open_workspace_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: None,
            prompt: None,
            from_routine_id: None,
            model: None,
            thinking: None,
            fast: None,
        })
        .await
        .unwrap();
    rig.say(
        &t4.chat_id,
        "Please write a standalone Python script to parse CSV sales reports.",
    )
    .await;
    let t4_turn1 = rig.seen_in(&t4.chat_id).last().unwrap().clone();
    assert!(
        !t4_turn1
            .prompt
            .contains("[Relevant recent context for this message]"),
        "unrelated prompt must produce zero recall injection: {}",
        t4_turn1.prompt
    );

    // Open Topic 5 (short greeting -> zero recall injection, and Turn 2 still doesn't recall).
    let t5 = rig
        .core
        .bots
        .open_workspace_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: None,
            prompt: None,
            from_routine_id: None,
            model: None,
            thinking: None,
            fast: None,
        })
        .await
        .unwrap();
    rig.say(&t5.chat_id, "你好").await;
    let t5_turn1 = rig.seen_in(&t5.chat_id).last().unwrap().clone();
    assert!(
        !t5_turn1
            .prompt
            .contains("[Relevant recent context for this message]"),
        "short greeting must produce zero recall: {}",
        t5_turn1.prompt
    );

    // Real-time Memory sync across already-open sibling topics:
    // Topic 1 writes `/workspace/MEMORY.md` via the `memory` tool -> Topic 2 sees it on its next turn once.
    let mem_write = rig
        .core
        .memory
        .tool(
            &topic_1,
            "memory",
            serde_json::json!({
                "command": "create",
                "path": "/workspace/MEMORY.md",
                "file_text": "- Always keep PRs scoped to one worktree.\n"
            }),
            None,
        )
        .await
        .unwrap();
    assert!(mem_write.contains("/workspace/MEMORY.md"), "{mem_write}");

    rig.say(&topic_2, "checking next turn after memory write")
        .await;
    let t2_after_mem = rig.seen_in(&topic_2).last().unwrap().clone();
    assert!(
        t2_after_mem
            .prompt
            .contains("Memory updated since this topic opened: /workspace/MEMORY.md"),
        "open sibling topic_2 must see real-time MEMORY.md update: {}",
        t2_after_mem.prompt
    );
    // Next turn with no further MEMORY.md edit: must not repeat the notice.
    rig.say(&topic_2, "one more turn without memory changes")
        .await;
    let t2_no_repeat = rig.seen_in(&topic_2).last().unwrap().clone();
    assert!(
        !t2_no_repeat
            .prompt
            .contains("Memory updated since this topic opened:"),
        "must not repeat memory update notice: {}",
        t2_no_repeat.prompt
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rollover_topic_keeps_previous_summary_while_fresh_topic_stays_slim() {
    let rig = Rig::new().await;
    let bot = rig.create_bot(false).await;
    let first = bot.chat_id.clone();

    rig.say(
        &first,
        "Let's finalize the rollover architecture and ship tests.",
    )
    .await;
    // Trigger explicit `/topic` rollover (SegmentReason::Owner -> continuation rollover).
    rig.say(&first, "/topic").await;
    rig.tick(now()).await;
    let rolled = rig.bot(&bot.id).chat_id;
    assert_ne!(rolled, first);

    let rolled_digest = rig
        .core
        .bots
        .topic_digest(&rolled)
        .unwrap()
        .text
        .unwrap_or_default();
    assert!(
        rolled_digest.contains(&format!("(read_history session_id {first})")),
        "rollover topic must carry previous topic summary slot: {rolled_digest}"
    );
    assert!(
        !rolled_digest.contains("Decisions your owner made"),
        "{rolled_digest}"
    );

    // Meanwhile, opening a fresh independent parallel topic produces only a lightweight catalog.
    let fresh = rig
        .core
        .bots
        .open_workspace_topic(p::OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title: None,
            prompt: None,
            from_routine_id: None,
            model: None,
            thinking: None,
            fast: None,
        })
        .await
        .unwrap();
    let fresh_digest = rig
        .core
        .bots
        .topic_digest(&fresh.chat_id)
        .unwrap()
        .text
        .unwrap_or_default();
    assert!(
        fresh_digest.contains("Recent topics"),
        "fresh topic must use lightweight recent topics catalog: {fresh_digest}"
    );
    assert!(
        !fresh_digest.contains("Its summary isn't written yet"),
        "fresh topic must not inject full previous summary block: {fresh_digest}"
    );
}

/// The migration on a copy of a real store, by hand (`#[ignore]`d).
mod copy;
