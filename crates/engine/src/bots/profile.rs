//! What a bot thread's run may do, derived from (chat, bot row, origin) when
//! the run spawns (docs/design/agent-bots.md §4.4).
//!
//! Spawn time fixes what a run *can* call: its tool allowlist, its system
//! prompt and its workspace roots. Whether a call is *allowed* is decided per
//! call by the bot tools, which re-read the bot row, so neither scope nor
//! capabilities live in the profile.

use cypher_harness::BotRunEnv;
use cypher_proto::{
    Bot, BotOrigin, BotThread, Chat, PermissionPromptKind, SandboxLevel, UserInputQuestion,
};

use super::{activity, memory, network, prompt, shortcuts, work};
use crate::host::workspace_host::WorkspaceHost;

/// The run env for a bot thread; `None` for every other chat, a project
/// routine's session included. A thread whose bot row is gone still runs
/// locked down, seeing nothing.
pub fn bot_env(workspace: &WorkspaceHost, chat: &Chat) -> Option<BotRunEnv> {
    let marker = chat.bot.as_ref().filter(|m| m.is_bot_thread())?;
    let mut bot = workspace.bot(&marker.bot_id).ok().flatten();
    // A peer thread describes the scope it reads (bot ∩ connection) and
    // who is asking.
    if let Some(bot) = bot.as_mut() {
        let chats = workspace.read_chats().unwrap_or_default();
        if let Some(scope) = network::peer_scope(workspace, bot, marker, &chats) {
            bot.scope = scope;
        }
    }
    let asker = network::asker(workspace, marker);
    let spaces = workspace.read_spaces().unwrap_or_default();
    let devices = workspace.read_devices().unwrap_or_default();
    let workspace_roots = bot
        .as_ref()
        .map(|bot| work::workspace_roots_for_chat(workspace, bot, marker, Some(&chat.id)))
        .unwrap_or_default();
    // The workspace's own chat opens with how it works (prompt.rs).
    let main = (marker.origin == BotOrigin::Owner && marker.is_main())
        .then_some(workspace_roots.as_slice());
    let mut system_prompt = match &bot {
        Some(bot) => prompt::system_prompt(
            bot,
            marker.origin,
            asker.as_ref().map(network::as_asker).as_ref(),
            main,
            &spaces,
            &devices,
        ),
        None => prompt::orphan_prompt(),
    };
    if let Some(bot) = &bot {
        // The workspace's own chat says what it can do in its opening and
        // leaves how to use each tool to the tool's description; other
        // threads get their track's sections.
        let sections = if main.is_some() {
            vec![
                network::network_prompt(workspace, bot, marker),
                prompt::owner_instructions(bot, marker.origin),
            ]
        } else {
            vec![
                work::work_prompt(workspace, bot, marker),
                activity::activity_prompt(marker),
                network::network_prompt(workspace, bot, marker),
                // Last, so they read as the final word on how to work.
                prompt::owner_instructions(bot, marker.origin),
            ]
        };
        for section in sections.into_iter().flatten() {
            system_prompt.push_str("\n\n");
            system_prompt.push_str(&section);
        }
    }
    let mut tools = tools_for(marker, bot.as_ref());
    // A routine granted Work directly gets Pi's own tools too; the bot row
    // and the routine are re-read on every call (the direct-tool gate).
    if let Some(bot) = &bot
        && work::works_directly(workspace, bot, marker)
    {
        for tool in cypher_proto::BOT_DIRECT_TOOLS {
            if !tools.iter().any(|t| t == tool) {
                tools.push(tool.to_string());
            }
        }
    }
    let bot_name = bot
        .as_ref()
        .map(|bot| bot.name.trim())
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    Some(BotRunEnv {
        bot_id: marker.bot_id.clone(),
        bot_name,
        origin: marker.origin,
        tools,
        system_prompt,
        workspace_roots,
    })
}

/// The tool allowlist of a thread: the read tools for every origin, then
/// what each track adds for this thread and the bot's capabilities (Pi's
/// tools with *Work directly*, coordination, notes, the network, and in the
/// owner's chat [`OWNER_CHAT_TOOLS`]). A deleted bot's thread keeps only the
/// read tools, which see nothing.
pub fn tools_for(marker: &cypher_proto::BotChat, bot: Option<&Bot>) -> Vec<String> {
    let mut tools: Vec<String> = cypher_proto::BOT_TOOLS
        .iter()
        .map(|tool| tool.to_string())
        .collect();
    // Memory (docs/design/memory.md): every thread but a peer's; the
    // memory service decides per call what each one may read and write.
    if marker.origin != BotOrigin::Peer {
        tools.extend(cypher_proto::MEMORY_TOOLS.iter().map(|t| t.to_string()));
    }
    if bot.is_some() {
        let owner_chat = marker
            .is_owner_chat()
            .then_some(OWNER_CHAT_TOOLS.as_slice());
        // `ask_user` wherever a question waits for the owner: the rule that
        // decides whether a run's question waits or fails decides the tool.
        let asks = may_ask_owner(marker).then_some(ASK_USER_TOOL);
        for tool in work::work_tools(marker, bot)
            .into_iter()
            .chain(memory::memory_tools(marker, bot))
            .chain(shortcuts::shortcut_tools(marker))
            .chain(activity::activity_tools(marker))
            .chain(network::network_tools(marker, bot))
            .chain(owner_chat.into_iter().flatten().copied())
            .chain(asks)
        {
            if !tools.iter().any(|t| t == tool) {
                tools.push(tool.to_string());
            }
        }
    }
    tools
}

/// The tools a session has that the workspace's own chat with its owner
/// gets too, and no other thread: a peer's questions, routines and
/// orchestration threads run in the background or for someone else.
///
/// - `codemode` calls MCP tools from scripts and `tool_search` loads the
///   deferred ones; Pi offers MCP tools only through them (unless a server
///   is `direct`), and a run whose allowlist names neither starts without
///   MCP at all (the pi harness passes `--no-mcp`).
/// - `web_search` and `url_context` (pi-web-search) read the web.
///
/// What they read is untrusted: memory's taint rule holds the run's writes
/// for review after a web or MCP call, scripts' nested calls included.
/// (`ask_user` follows [`may_ask_owner`] instead.)
pub const OWNER_CHAT_TOOLS: [&str; 4] = [
    cypher_proto::view::CODEMODE_TOOL,
    cypher_proto::view::TOOL_SEARCH_TOOL,
    "web_search",
    "url_context",
];

/// Cypher's question tool (docs/design/commands.md §4), which every plain
/// session has.
pub const ASK_USER_TOOL: &str = "ask_user";

/// Whether a bot thread's questions reach its owner, so its run may ask
/// them ([`ASK_USER_TOOL`]): the owner's own chat (they are watching it) and
/// a routine's thread (its questions wait in Needs you, as a project
/// routine's session's do). Not an orchestration thread, which is
/// unattended ([`is_unattended`]: a question fails its work), nor a peer's,
/// which answers someone else (nor a closed topic, which never runs).
pub fn may_ask_owner(marker: &cypher_proto::BotChat) -> bool {
    !unattended_thread(marker)
        && match marker.origin {
            BotOrigin::Owner => marker.is_main(),
            BotOrigin::Routine => true,
            BotOrigin::Peer => false,
        }
}

/// A thread nobody watches ([`is_unattended`]).
fn unattended_thread(marker: &cypher_proto::BotChat) -> bool {
    matches!(marker.thread, BotThread::Work { .. })
}

/// The permission level a bot thread's run spawns with, decided by the
/// engine whatever the chat row says: workspace-write for an owner thread
/// with *Work directly* and checkouts on this device, read-only for every
/// other bot thread (§4.4). `None` for other chats.
pub fn run_sandbox(workspace: &WorkspaceHost, chat: &Chat) -> Option<SandboxLevel> {
    work::run_sandbox(workspace, chat)
}

/// Whether nobody watches this chat's runs, so they must never wait for an
/// answer: the engine denies every question and approval such a run asks
/// and settles the run as failed. Orchestration
/// threads, which are hidden: a permission prompt there would stall the
/// work where nobody sees it, so it fails the work instead (§6.5).
/// Routine threads and project routine sessions instead wait for their
/// owner in Needs you, on both scheduled and manual runs.
pub fn is_unattended(_workspace: &WorkspaceHost, chat: &Chat) -> bool {
    chat.bot.as_ref().is_some_and(unattended_thread)
}

/// An unattended run the engine stopped because it asked for input. The
/// engine hands it to its unattended-stop listeners; the bot scheduler's
/// settles the routine or task run as failed with this reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnattendedStop {
    pub chat_id: String,
    /// The error the transcript shows, naming what the run tried to ask.
    pub reason: String,
}

/// The transcript error for an unattended run stopped by `questions`.
pub fn unattended_stop_reason(questions: &[UserInputQuestion]) -> String {
    let asked = questions
        .first()
        .map(|question| match &question.permission {
            Some(prompt) => format!(
                "ask for approval to {}",
                match prompt.kind {
                    PermissionPromptKind::Escalate => "run a command outside the sandbox",
                    PermissionPromptKind::Access => "reach files beyond its defaults",
                    PermissionPromptKind::Network => "reach a domain the network filter blocks",
                    PermissionPromptKind::Tool => "use a tool that asks first",
                }
            ),
            None => {
                let line = question.question.lines().next().unwrap_or_default().trim();
                if line.is_empty() {
                    "ask a question".to_string()
                } else {
                    format!("ask \"{line}\"")
                }
            }
        });
    format!(
        "This run is unattended, so it couldn't {}. It stopped.",
        asked.as_deref().unwrap_or("ask a question")
    )
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use cypher_proto::BotChat;

    use super::*;
    use crate::bots::refuse_widening_command;

    fn chat(bot: Option<BotChat>) -> Chat {
        Chat {
            id: "c1".into(),
            device_id: "dev".into(),
            title: None,
            archived: false,
            pinned: false,
            cwd: None,
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: DateTime::from_timestamp_millis(0).unwrap(),
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: None,
            room_gen: None,
            child: None,
            bot,
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        }
    }

    fn bot_row() -> Bot {
        Bot {
            id: "b1".into(),
            name: "Bot".into(),
            icon: None,
            color: None,
            host_device_id: "dev".into(),
            chat_id: "c1".into(),
            instructions: None,
            scope: Default::default(),
            capabilities: Default::default(),
            paused: false,
            created_at: DateTime::from_timestamp_millis(0).unwrap(),
            plans: Default::default(),
            session_choice: Default::default(),
            topics: Default::default(),
            bot_room_id: None,
            migrated_at: None,
        }
    }

    #[test]
    fn network_tools_reach_owner_threads_only() {
        let bot = bot_row();
        let owner = tools_for(&BotChat::owner("b1"), Some(&bot));
        for tool in cypher_proto::BOT_NETWORK_TOOLS {
            assert!(owner.iter().any(|t| t == tool), "{tool}");
        }
        for origin in [BotOrigin::Routine, BotOrigin::Peer] {
            let thread = BotChat::thread(
                "b1",
                origin,
                cypher_proto::BotThread::Peer {
                    connection_id: "cn".into(),
                },
            );
            let tools = tools_for(&thread, Some(&bot));
            assert!(
                cypher_proto::BOT_NETWORK_TOOLS
                    .iter()
                    .all(|tool| !tools.iter().any(|t| t == tool)),
                "{origin:?}: {tools:?}"
            );
        }
    }

    #[test]
    fn only_the_owners_own_chat_gets_a_sessions_tools() {
        let bot = bot_row();
        let reaches = |marker: BotChat| {
            let tools = tools_for(&marker, Some(&bot));
            OWNER_CHAT_TOOLS.map(|tool| tools.iter().any(|t| t == tool))
        };
        let asks = |marker: BotChat| {
            tools_for(&marker, Some(&bot))
                .iter()
                .any(|t| t == ASK_USER_TOOL)
        };
        assert_eq!(reaches(BotChat::owner("b1")), [true; 4]);
        assert!(asks(BotChat::owner("b1")));
        let work = BotThread::Work {
            work_id: "w1".into(),
        };
        assert_eq!(
            reaches(BotChat::thread("b1", BotOrigin::Owner, work.clone())),
            [false; 4]
        );
        assert!(
            !asks(BotChat::thread("b1", BotOrigin::Owner, work)),
            "orchestration is unattended"
        );
        let routine = BotThread::Routine {
            routine_id: "r1".into(),
        };
        assert_eq!(
            reaches(BotChat::thread("b1", BotOrigin::Routine, routine.clone())),
            [false; 4]
        );
        // A routine's thread asks its owner, who answers in Needs you, as a
        // project routine's session does (commands.md §16).
        assert!(asks(BotChat::thread("b1", BotOrigin::Routine, routine)));
        let peer = BotThread::Peer {
            connection_id: "cn".into(),
        };
        assert_eq!(
            reaches(BotChat::thread("b1", BotOrigin::Peer, peer.clone())),
            [false; 4]
        );
        assert!(!asks(BotChat::thread("b1", BotOrigin::Peer, peer)));
        assert!(!asks(BotChat::thread(
            "b1",
            BotOrigin::Owner,
            BotThread::Segment
        )));
        // A deleted bot's thread keeps only the read tools.
        assert!(
            !tools_for(&BotChat::owner("b1"), None)
                .iter()
                .any(|t| OWNER_CHAT_TOOLS.contains(&t.as_str()))
        );
    }

    #[test]
    fn retired_decision_tools_are_never_offered() {
        let bot = bot_row();
        for marker in [
            BotChat::owner("b1"),
            BotChat::thread(
                "b1",
                BotOrigin::Owner,
                BotThread::Work {
                    work_id: "w1".into(),
                },
            ),
            BotChat::thread(
                "b1",
                BotOrigin::Routine,
                BotThread::Routine {
                    routine_id: "r1".into(),
                },
            ),
            BotChat::thread(
                "b1",
                BotOrigin::Peer,
                BotThread::Peer {
                    connection_id: "cn".into(),
                },
            ),
        ] {
            let tools = tools_for(&marker, Some(&bot));
            for retired in cypher_proto::BOT_DECISION_TOOLS {
                assert!(
                    !tools.iter().any(|t| t == retired),
                    "retired tool {retired} must not be exposed to {marker:?}: {tools:?}"
                );
            }
        }
    }

    #[test]
    fn every_origin_gets_the_read_tools_and_all_but_peers_memory() {
        for origin in [BotOrigin::Owner, BotOrigin::Routine] {
            let tools = tools_for(&BotChat::new("b1", origin), None);
            assert_eq!(
                tools[..cypher_proto::BOT_TOOLS.len()],
                cypher_proto::BOT_TOOLS
            );
            assert_eq!(
                tools[cypher_proto::BOT_TOOLS.len()..],
                cypher_proto::MEMORY_TOOLS
            );
        }
        assert_eq!(
            tools_for(&BotChat::new("b1", BotOrigin::Peer), None),
            cypher_proto::BOT_TOOLS
        );
    }

    /// The workspace's own chat reads top to bottom: what it can do, what
    /// it sees, how the chat around it works, and the owner's instructions
    /// last.
    #[tokio::test]
    async fn the_workspace_chat_prompt_reads_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let ws = WorkspaceHost::open(
            std::sync::Arc::new(cypher_sync::DocsStore::open(dir.path()).unwrap()),
            crate::host::workspace_host::WorkspaceHostConfig {
                device_id: "dev".into(),
                device_name: "Local".into(),
                platform: "linux".into(),
                org_id: "org".into(),
                user_id: "user".into(),
                edge: None,
                allow_device_rejoin: false,
            },
        )
        .unwrap();
        let bot = Bot {
            instructions: Some("Answer in German.".into()),
            capabilities: cypher_proto::BotCapabilities::new_bot(),
            ..bot_row()
        };
        let main = chat(Some(BotChat::owner("b1")));
        ws.create_bot(&bot, &main).unwrap();
        let prompt = bot_env(&ws, &main).expect("a bot run").system_prompt;
        let at = |text: &str| {
            prompt
                .find(text)
                .unwrap_or_else(|| panic!("{text:?} in:\n{prompt}"))
        };
        let order = [
            at("What you can do:"),
            at("What you can see:"),
            at("How this chat works:"),
            at("Your owner's instructions:\nAnswer in German."),
        ];
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{prompt}");
        assert!(prompt.trim_end().ends_with("Answer in German."));
        // Each tool's use is its description's, not a section here.
        for section in ["Routines:", "Shortcuts:", "Your activity:", "in practice:"] {
            assert!(!prompt.contains(section), "{section}");
        }
    }

    #[tokio::test]
    async fn routines_can_wait_for_input_but_orchestration_cannot() {
        let dir = tempfile::tempdir().unwrap();
        let ws = WorkspaceHost::open(
            std::sync::Arc::new(cypher_sync::DocsStore::open(dir.path()).unwrap()),
            crate::host::workspace_host::WorkspaceHostConfig {
                device_id: "dev".into(),
                device_name: "Local".into(),
                platform: "linux".into(),
                org_id: "org".into(),
                user_id: "user".into(),
                edge: None,
                allow_device_rejoin: false,
            },
        )
        .unwrap();
        assert!(!is_unattended(&ws, &chat(None)));
        assert!(!is_unattended(&ws, &chat(Some(BotChat::owner("b1")))));
        assert!(!is_unattended(
            &ws,
            &chat(Some(BotChat::new("b1", BotOrigin::Peer)))
        ));
        assert!(!is_unattended(
            &ws,
            &chat(Some(BotChat::new("b1", BotOrigin::Routine)))
        ));
        assert!(is_unattended(
            &ws,
            &chat(Some(BotChat::thread(
                "b1",
                BotOrigin::Owner,
                BotThread::Work {
                    work_id: "w".into()
                }
            )))
        ));

        // A project routine can wait too, and keeps its plain-session profile.
        let session = chat(Some(BotChat::thread(
            "b1",
            BotOrigin::Routine,
            BotThread::RoutineSession {
                routine_id: "r".into(),
            },
        )));
        assert!(!is_unattended(&ws, &session));
        assert!(bot_env(&ws, &session).is_none());
        assert!(run_sandbox(&ws, &session).is_none());
    }

    #[test]
    fn unattended_stops_name_what_the_run_asked() {
        let question = |text: &str, kind: Option<PermissionPromptKind>| UserInputQuestion {
            id: "q".into(),
            header: "h".into(),
            question: text.into(),
            options: Vec::new(),
            multi_select: false,
            permission: kind.map(|kind| cypher_proto::PermissionPrompt {
                kind,
                tool_call_id: None,
                card: None,
            }),
            asked_by: None,
        };
        assert_eq!(
            unattended_stop_reason(&[question(
                "Run this command outside the sandbox?\n\nContext:",
                Some(PermissionPromptKind::Escalate)
            )]),
            "This run is unattended, so it couldn't ask for approval to run a command \
             outside the sandbox. It stopped."
        );
        assert_eq!(
            unattended_stop_reason(&[question("Which approach?\nmore", None)]),
            "This run is unattended, so it couldn't ask \"Which approach?\". It stopped."
        );
        assert_eq!(
            unattended_stop_reason(&[]),
            "This run is unattended, so it couldn't ask a question. It stopped."
        );
    }

    #[test]
    fn slash_commands_follow_the_origin() {
        let plain = chat(None);
        let owner = chat(Some(BotChat::owner("b1")));
        for prompt in [
            "/scripts on",
            "/goal x",
            "/orchestrate",
            "/compact",
            "hi /goal",
        ] {
            refuse_widening_command(&plain, prompt).expect("ordinary chats run every command");
        }
        for prompt in ["  /goal ship it", "/orchestrate"] {
            let err = refuse_widening_command(&owner, prompt).unwrap_err();
            assert!(
                err.to_string()
                    .contains("isn't available in a workspace chat")
            );
        }
        for prompt in ["/compact", "what changed?", "see /goal", "/scripts off"] {
            refuse_widening_command(&owner, prompt).expect("owner threads keep the rest");
        }
        // /scripts only switches codemode in the owner's chat, whose
        // allowlist names it; an orchestration thread's does not.
        let work = chat(Some(BotChat::thread(
            "b1",
            BotOrigin::Owner,
            BotThread::Work {
                work_id: "w1".into(),
            },
        )));
        for prompt in ["/scripts on", "/goal x"] {
            let err = refuse_widening_command(&work, prompt).unwrap_err();
            assert!(
                err.to_string()
                    .contains("isn't available in a workspace chat")
            );
        }
        for origin in [BotOrigin::Routine, BotOrigin::Peer] {
            let thread = chat(Some(BotChat::new("b1", origin)));
            for prompt in ["/compact", " /model x", "/", "/scripts"] {
                let err = refuse_widening_command(&thread, prompt).unwrap_err();
                assert!(err.to_string().contains("Slash commands aren't available"));
            }
            refuse_widening_command(&thread, "what changed? a/b").expect("plain prompts run");
        }
        // A project routine's session runs as a plain session: every
        // command, `/goal` included (its own rules decide, commands.md §16).
        let session = chat(Some(BotChat::thread(
            "b1",
            BotOrigin::Routine,
            BotThread::RoutineSession {
                routine_id: "r1".into(),
            },
        )));
        for prompt in ["/goal x", "/compact", "/scripts on"] {
            refuse_widening_command(&session, prompt).expect("a routine session runs it");
        }
    }

    #[tokio::test]
    async fn bot_env_populates_trimmed_bot_name_and_omits_blank_or_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let ws = WorkspaceHost::open(
            std::sync::Arc::new(cypher_sync::DocsStore::open(dir.path()).unwrap()),
            crate::host::workspace_host::WorkspaceHostConfig {
                device_id: "dev".into(),
                device_name: "Local".into(),
                platform: "linux".into(),
                org_id: "org".into(),
                user_id: "user".into(),
                edge: None,
                allow_device_rejoin: false,
            },
        )
        .unwrap();
        let mut named = bot_row();
        named.id = "b-named".into();
        named.name = "  cypher  ".into();
        let mut blank = bot_row();
        blank.id = "b-blank".into();
        blank.name = "   ".into();
        ws.batch(|doc| -> Result<(), cypher_doc::DocError> {
            doc.upsert_bot(&named)?;
            doc.upsert_bot(&blank)
        })
        .unwrap();

        let env = bot_env(&ws, &chat(Some(BotChat::owner("b-named")))).unwrap();
        assert_eq!(env.bot_name.as_deref(), Some("cypher"));

        let env = bot_env(&ws, &chat(Some(BotChat::owner("b-blank")))).unwrap();
        assert_eq!(env.bot_name, None);

        let env = bot_env(&ws, &chat(Some(BotChat::owner("b-deleted")))).unwrap();
        assert_eq!(env.bot_name, None);
    }
}
