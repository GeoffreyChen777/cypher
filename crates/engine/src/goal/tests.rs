//! One test per transition of docs/design/commands.md §3 (step 3's list).

use super::*;
use serde_json::json;

const NOW: i64 = 1_000_000;

fn settings() -> GoalSettings {
    GoalSettings::default()
}

fn start(objective: &str) -> ChatGoal {
    let out = apply_command(
        None,
        parse_command(objective).unwrap(),
        &settings(),
        GoalOrigin::Owner,
        NOW,
    );
    assert!(out.changed);
    assert_eq!(out.intent, Some((IntentKind::Start, None)));
    out.goal.unwrap()
}

fn completed(goal: &mut ChatGoal, tally: TurnTally, owned: bool) -> TurnOutcome {
    on_turn_end(goal, &TurnEnd::Completed, &tally, owned, &settings(), NOW)
}

fn tool_turn() -> TurnTally {
    TurnTally {
        messages: 2,
        tokens: 100,
        tool_called: true,
        text: "did things".into(),
    }
}

#[test]
fn parses_pi_goals_syntax_and_cyphers_flags() {
    assert_eq!(parse_command(""), Ok(GoalCommand::Show));
    assert_eq!(parse_command("status"), Ok(GoalCommand::Show));
    assert_eq!(parse_command("pause"), Ok(GoalCommand::Pause));
    assert_eq!(parse_command("stop"), Ok(GoalCommand::Clear));
    assert_eq!(parse_command("pause now"), Err("Usage: /goal pause".into()));
    assert_eq!(parse_command("resume x"), Err("Usage: /goal resume".into()));
    assert_eq!(
        parse_command("--tokens 100k --time 2h ship \"it now\""),
        Ok(GoalCommand::Start {
            spec: GoalSpec {
                objective: "ship it now".into(),
                tokens: Some(100_000),
                time_secs: Some(7_200),
            },
            replace: false,
        })
    );
    assert!(matches!(
        parse_command("--replace x"),
        Ok(GoalCommand::Start { replace: true, .. })
    ));
    assert_eq!(
        parse_command("edit --tokens 1.5m y"),
        Ok(GoalCommand::Edit(GoalSpec {
            objective: "y".into(),
            tokens: Some(1_500_000),
            time_secs: None
        }))
    );
    assert_eq!(
        parse_command("--tokens"),
        Err("Usage: /goal --tokens 100k <goal_to_complete>".into())
    );
    assert_eq!(
        parse_command("--tokens lots x"),
        Err("Invalid token budget: lots".into())
    );
    assert_eq!(
        parse_command("edit"),
        Err("Usage: /goal edit <goal_to_complete>".into())
    );
    let long = "x".repeat(GOAL_OBJECTIVE_MAX + 1);
    assert!(parse_command(&long).unwrap_err().contains("too long"));
    assert_eq!(parse_duration("1h30m"), Some(5_400));
    assert_eq!(parse_duration("45"), Some(2_700));
    assert_eq!(parse_duration("soon"), None);
    assert_eq!(format_token_count(12_345), "12.3k");
    assert_eq!(format_token_count(2_000_000), "2m");
}

#[test]
fn a_reply_quotes_the_objective_as_one_sentence() {
    let reply = |objective: &str| {
        apply_command(
            None,
            parse_command(objective).unwrap(),
            &settings(),
            GoalOrigin::Owner,
            NOW,
        )
        .reply
    };
    assert!(reply("Write docs").starts_with("Goal started: Write docs. Automatic"));
    assert!(reply("Write docs.").starts_with("Goal started: Write docs. Automatic"));
    assert!(reply("Is it done?").starts_with("Goal started: Is it done? Automatic"));
    let unfinished = apply_command(
        Some(start("first.")),
        parse_command("second").unwrap(),
        &settings(),
        GoalOrigin::Owner,
        NOW,
    );
    assert!(
        unfinished
            .reply
            .starts_with("A goal is unfinished: first. Use")
    );
}

#[test]
fn start_refuses_an_unfinished_goal_unless_replaced() {
    let goal = start("first");
    let refused = apply_command(
        Some(goal.clone()),
        parse_command("second").unwrap(),
        &settings(),
        GoalOrigin::Owner,
        NOW,
    );
    assert!(!refused.changed);
    assert!(refused.reply.starts_with("A goal is unfinished: first."));
    assert_eq!(refused.goal, Some(goal.clone()));
    let replaced = apply_command(
        Some(goal.clone()),
        parse_command("--replace second").unwrap(),
        &settings(),
        GoalOrigin::Owner,
        NOW,
    );
    let new = replaced.goal.unwrap();
    assert!(replaced.reply.starts_with("Goal replaced: second."));
    assert_ne!(new.id, goal.id);
}

#[test]
fn edit_rotates_the_id_keeps_usage_and_reactivates() {
    let mut goal = start("first");
    goal.tokens_used = 500;
    goal.automatic_responses = 7;
    let out = apply_command(
        Some(goal.clone()),
        parse_command("edit second").unwrap(),
        &settings(),
        GoalOrigin::Owner,
        NOW + 1,
    );
    let edited = out.goal.unwrap();
    assert_ne!(edited.id, goal.id);
    assert_eq!(edited.tokens_used, 500, "usage is not reset");
    assert_eq!(edited.automatic_responses, 0, "a new safety epoch");
    assert_eq!(out.intent, Some((IntentKind::Edit, None)));
    // A paused goal stays paused when edited (pi-goal editedGoalStatus).
    goal.status = goal_status::PAUSED.into();
    let out = apply_command(
        Some(goal),
        parse_command("edit third").unwrap(),
        &settings(),
        GoalOrigin::Owner,
        NOW,
    );
    assert_eq!(out.goal.unwrap().status, "paused");
    assert_eq!(out.intent, None);
}

#[test]
fn pause_interrupts_and_resume_starts_a_new_epoch_with_a_new_id() {
    let mut goal = start("work");
    goal.automatic_responses = 25;
    let paused = apply_command(
        Some(goal.clone()),
        GoalCommand::Pause,
        &settings(),
        GoalOrigin::Owner,
        NOW + 5_000,
    );
    assert!(paused.interrupt);
    let paused_goal = paused.goal.unwrap();
    assert_eq!(paused_goal.status, "paused");
    assert_eq!(paused_goal.active_secs, 5);
    assert_eq!(paused_goal.active_since, None);
    let again = apply_command(
        Some(paused_goal.clone()),
        GoalCommand::Pause,
        &settings(),
        GoalOrigin::Owner,
        NOW,
    );
    assert!(again.reply.contains("only active goals can be paused"));
    let resumed = apply_command(
        Some(paused_goal.clone()),
        GoalCommand::Resume,
        &settings(),
        GoalOrigin::Owner,
        NOW + 9_000,
    );
    let goal = resumed.goal.unwrap();
    assert_eq!(goal.status, "active");
    assert_ne!(goal.id, paused_goal.id);
    assert_eq!(goal.automatic_responses, 0);
    assert_eq!(goal.active_since, Some(NOW + 9_000));
    assert_eq!(
        resumed.intent,
        Some((IntentKind::Resume, Some("paused".into())))
    );
    assert!(resumed.reply.starts_with("Goal resumed from paused: work."));
}

#[test]
fn resume_wakes_a_waiting_goal_and_refuses_a_spent_budget() {
    let mut goal = start("--tokens 1k work");
    goal.waiting = Some(GoalWait {
        reason: "CI".into(),
        resume_at: None,
        cause: "tool".into(),
    });
    let woke = apply_command(
        Some(goal.clone()),
        GoalCommand::Resume,
        &settings(),
        GoalOrigin::Owner,
        NOW,
    );
    assert_eq!(woke.intent, Some((IntentKind::Wake, Some("CI".into()))));
    assert_eq!(
        woke.goal.as_ref().unwrap().id,
        goal.id,
        "a wake keeps the id"
    );
    goal.waiting = None;
    goal.status = goal_status::BUDGET_LIMITED.into();
    goal.tokens_used = 1_000;
    let refused = apply_command(
        Some(goal),
        GoalCommand::Resume,
        &settings(),
        GoalOrigin::Owner,
        NOW,
    );
    assert_eq!(refused.reply, "Goal token budget is still reached: 1k/1k");
}

#[test]
fn clear_drops_the_goal_without_interrupting() {
    let out = apply_command(
        Some(start("x")),
        GoalCommand::Clear,
        &settings(),
        GoalOrigin::Owner,
        NOW,
    );
    assert_eq!(out.goal, None);
    assert!(out.changed && !out.interrupt);
    assert_eq!(out.reply, "Goal cleared: x");
    let none = apply_command(
        None,
        GoalCommand::Clear,
        &settings(),
        GoalOrigin::Owner,
        NOW,
    );
    assert_eq!(none.reply, "No active goal.");
}

#[test]
fn goal_complete_checks_id_summary_and_contradictions() {
    let mut goal = start("x");
    let id = goal.id.clone();
    let call = |goal: &mut ChatGoal, args: Value| apply_tool(Some(goal), GOAL_COMPLETE, &args, NOW);
    assert_eq!(
        apply_tool(None, GOAL_COMPLETE, &json!({}), NOW).text,
        "Goal completion rejected: no active goal."
    );
    assert_eq!(
        call(&mut goal, json!({"goal_id": "old", "summary": "done"})).text,
        "Goal completion rejected: goal_id does not match the active goal."
    );
    assert_eq!(
        call(&mut goal, json!({"summary": "done"})).text,
        "Goal completion rejected: missing goal_id."
    );
    assert_eq!(
        call(&mut goal, json!({"goal_id": id, "summary": " "})).text,
        "Goal completion rejected: summary is empty."
    );
    for contradiction in ["Not yet complete", "tests still failing", "It's not done"] {
        assert_eq!(
            call(&mut goal, json!({"goal_id": id, "summary": contradiction})).text,
            "Goal completion rejected: summary says the goal is not complete.",
            "{contradiction}"
        );
    }
    assert_eq!(goal.status, "active", "rejections change nothing");
    let ok = call(
        &mut goal,
        json!({"goal_id": id, "summary": "Shipped; I could not complete the optional part"}),
    );
    assert!(ok.accepted);
    assert_eq!(goal.status, "complete");
    assert_eq!(
        call(&mut goal, json!({"goal_id": id, "summary": "again"})).text,
        "Goal completion rejected: goal is complete, not active."
    );
}

#[test]
fn goal_blocked_needs_three_turns_and_evidence() {
    let mut goal = start("x");
    let id = goal.id.clone();
    let call = |goal: &mut ChatGoal, args: Value| apply_tool(Some(goal), GOAL_BLOCKED, &args, NOW);
    let base = json!({"goal_id": id, "reason": "need a key", "evidence": "401 three times"});
    let mut two = base.clone();
    two["repeated_turns"] = 2.into();
    assert_eq!(
        call(&mut goal, two).text,
        "goal_blocked rejected: repeated_turns must be at least 3."
    );
    let mut half = base.clone();
    half["repeated_turns"] = json!(3.5);
    assert_eq!(
        call(&mut goal, half).text,
        "goal_blocked rejected: repeated_turns must be a whole number."
    );
    let mut no_evidence = base.clone();
    no_evidence["evidence"] = "".into();
    no_evidence["repeated_turns"] = 3.into();
    assert_eq!(
        call(&mut goal, no_evidence).text,
        "goal_blocked rejected: evidence is empty."
    );
    let mut ok = base;
    ok["repeated_turns"] = 3.into();
    let reply = call(&mut goal, ok);
    assert!(reply.accepted);
    assert_eq!(reply.text, "Goal blocked: need a key");
    assert_eq!(goal.status, "blocked");
    assert_eq!(goal.stopped_reason.as_deref(), Some("need a key"));
}

#[test]
fn goal_wait_clamps_and_reports_both_values() {
    let mut goal = start("x");
    let id = goal.id.clone();
    let reply = apply_tool(
        Some(&mut goal),
        GOAL_WAIT,
        &json!({"goal_id": id, "reason": "CI", "resume_after_ms": 5}),
        NOW,
    );
    assert!(reply.accepted);
    assert_eq!(
        reply.text,
        "Goal waiting: CI\nRequested resume_after_ms 5 was clamped to 10000."
    );
    let waiting = goal.waiting.clone().unwrap();
    assert_eq!(waiting.resume_at, Some(NOW + 10_000));
    assert_eq!(waiting.cause, "tool");
    assert_eq!(goal.active_since, None, "the clock stops while waiting");
    let again = apply_tool(
        Some(&mut goal),
        GOAL_WAIT,
        &json!({"goal_id": id, "reason": "CI"}),
        NOW,
    );
    assert_eq!(again.text, "goal_wait rejected: goal is already waiting.");
    // A completed turn of a waiting goal sends nothing.
    let out = completed(&mut goal, tool_turn(), true);
    assert!(!out.continue_goal);
}

#[test]
fn a_finished_turn_counts_owned_responses_and_continues() {
    let mut goal = start("x");
    let out = completed(&mut goal, tool_turn(), true);
    assert!(out.continue_goal);
    assert_eq!(goal.automatic_responses, 2);
    assert_eq!(goal.tokens_used, 100);
    // A manual turn spends tokens but no automatic responses.
    let out = completed(&mut goal, tool_turn(), false);
    assert!(out.continue_goal);
    assert_eq!(goal.automatic_responses, 2);
    assert_eq!(goal.tokens_used, 200);
}

#[test]
fn the_automatic_limit_pauses_for_safety() {
    let mut goal = start("x");
    goal.automatic_responses = 24;
    let out = completed(&mut goal, tool_turn(), true);
    assert!(!out.continue_goal);
    assert_eq!(goal.status, "paused");
    assert_eq!(goal.safety_pause.as_deref(), Some("continuation_limit"));
    assert!(
        out.notice
            .unwrap()
            .starts_with("Automatic-work limit reached: 26 of 25")
    );
    assert_eq!(
        format_status(&goal, &settings(), NOW),
        "paused · automatic limit 26/25"
    );
}

#[test]
fn the_same_tool_free_answer_three_times_is_no_progress() {
    let mut goal = start("x");
    let words = |text: &str| TurnTally {
        messages: 1,
        tokens: 1,
        tool_called: false,
        text: text.into(),
    };
    assert!(completed(&mut goal, words("I will  now Work."), true).continue_goal);
    assert!(completed(&mut goal, words("i will now work."), true).continue_goal);
    let out = completed(&mut goal, words("I WILL NOW WORK."), true);
    assert!(!out.continue_goal);
    assert_eq!(goal.safety_pause.as_deref(), Some("no_progress"));
    // A tool call resets the count.
    let mut goal = start("x");
    completed(&mut goal, words("same"), true);
    completed(&mut goal, tool_turn(), true);
    assert_eq!(goal.tool_free_repeats, 0);
}

#[test]
fn budget_and_time_limits_stop_the_goal() {
    let mut goal = start("--tokens 150 x");
    let out = completed(&mut goal, tool_turn(), true);
    assert!(out.continue_goal);
    let out = completed(&mut goal, tool_turn(), true);
    assert!(!out.continue_goal);
    assert_eq!(goal.status, "budget_limited");
    let mut goal = start("--time 1m x");
    let out = on_turn_end(
        &mut goal,
        &TurnEnd::Completed,
        &tool_turn(),
        true,
        &settings(),
        NOW + 61_000,
    );
    assert!(!out.continue_goal);
    assert_eq!(goal.status, "time_limited");
}

#[test]
fn errors_become_a_quiet_wait_a_usage_stop_or_a_blocker() {
    let mut goal = start("x");
    let out = on_turn_end(
        &mut goal,
        &TurnEnd::Errored(Some("socket hang up".into())),
        &TurnTally::default(),
        true,
        &settings(),
        NOW,
    );
    assert!(!out.continue_goal);
    let waiting = goal.waiting.clone().unwrap();
    assert_eq!(waiting.cause, "provider_error");
    assert_eq!(waiting.resume_at, None, "no deadline: quiet until woken");
    // The next non-goal message wakes it.
    assert!(on_input(&mut goal, true, NOW));
    assert!(goal.waiting.is_none());

    let mut goal = start("x");
    on_turn_end(
        &mut goal,
        &TurnEnd::Errored(Some("You've hit your limit · resets 5pm".into())),
        &TurnTally::default(),
        true,
        &settings(),
        NOW,
    );
    assert_eq!(goal.status, "usage_limited");
    let retrying = GoalSettings {
        retry_usage_limits: true,
        ..settings()
    };
    let mut goal = start("x");
    on_turn_end(
        &mut goal,
        &TurnEnd::Errored(Some("429 insufficient_quota".into())),
        &TurnTally::default(),
        true,
        &retrying,
        NOW,
    );
    assert_eq!(
        goal.waiting.as_ref().unwrap().resume_at,
        Some(NOW + USAGE_LIMIT_RETRY_MS)
    );

    let mut goal = start("x");
    on_turn_end(
        &mut goal,
        &TurnEnd::Errored(Some(
            "prompt is too long: 210000 tokens > 200000 maximum".into(),
        )),
        &TurnTally::default(),
        true,
        &settings(),
        NOW,
    );
    assert_eq!(goal.status, "blocked");
    assert!(!is_context_overflow(
        "rate limit: too many tokens per minute"
    ));
}

#[test]
fn an_interrupted_turn_pauses() {
    let mut goal = start("x");
    let out = on_turn_end(
        &mut goal,
        &TurnEnd::Interrupted,
        &TurnTally::default(),
        true,
        &settings(),
        NOW,
    );
    assert_eq!(goal.status, "paused");
    assert!(!out.continue_goal);
}

#[test]
fn a_persons_message_supersedes_and_resets_the_epoch() {
    let mut goal = start("x");
    goal.pending = Some(intent_marker(IntentKind::Continue, "i1", None));
    goal.automatic_responses = 9;
    assert!(on_input(&mut goal, false, NOW));
    assert_eq!(goal.pending, None);
    assert_eq!(
        goal.automatic_responses, 9,
        "a plan's message keeps the epoch"
    );
    assert!(on_input(&mut goal, true, NOW));
    assert_eq!(goal.automatic_responses, 0);
}

#[test]
fn intents_round_trip() {
    let marker = intent_marker(IntentKind::Wake, "abc", Some("CI: build 42"));
    assert_eq!(
        parse_intent(&marker),
        Some((IntentKind::Wake, "abc", Some("CI: build 42")))
    );
    assert_eq!(
        parse_intent("continue:z"),
        Some((IntentKind::Continue, "z", None))
    );
    assert_eq!(parse_intent("bogus:z"), None);
}

#[test]
fn the_contract_rides_a_manual_message_once() {
    let goal = start("x");
    let (contract, marker) = contract_for_message(Some(&goal), None).unwrap();
    assert!(contract.starts_with("This Goal contract supersedes"));
    assert_eq!(contract_for_message(Some(&goal), Some(&marker)), None);
    // Compaction marks it stale: resent in full.
    assert!(contract_for_message(Some(&goal), Some(CONTRACT_STALE)).is_some());
    // Once the goal ends, the inactive contract goes once.
    let (inactive, marker) = contract_for_message(None, Some(&marker)).unwrap();
    assert_eq!(inactive, prompts::INACTIVE_CONTRACT);
    assert_eq!(contract_for_message(None, Some(&marker)), None);
    assert_eq!(
        contract_for_message(None, None),
        None,
        "never a goal: nothing"
    );
}

#[test]
fn settings_seed_from_pi_goal_json() {
    let dir = tempfile::tempdir().unwrap();
    let agent = dir.path().join("agent");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::write(
        agent.join("pi-goal.json"),
        r#"{"retryUsageLimits":true,"continuationLimits":{"automaticTurns":null,"noProgressTurns":5}}"#,
    )
    .unwrap();
    let data = dir.path().join("data");
    let seeded = GoalSettings::load(&data, Some(&agent));
    assert_eq!(
        seeded,
        GoalSettings {
            automatic_turns: None,
            no_progress_turns: Some(5),
            retry_usage_limits: true
        }
    );
    // Copied once: the host's file wins afterwards.
    std::fs::remove_file(agent.join("pi-goal.json")).unwrap();
    assert_eq!(GoalSettings::load(&data, Some(&agent)), seeded);
    assert_eq!(
        GoalSettings::load(&dir.path().join("none"), None),
        settings()
    );
    assert!(!dir.path().join("none").join(SETTINGS_FILE).exists());
}

#[test]
fn a_pi_goal_goal_is_carried_over_paused() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("s.jsonl");
    let entry = |data: Value| {
        json!({"type": "custom", "customType": "goal-state", "data": data, "id": "x"}).to_string()
    };
    let active = json!({"goal": {"id": "old", "text": "Finish the port", "status": "active",
        "startedAt": 1, "updatedAt": 2, "iteration": 4, "tokenBudget": 50000, "tokensUsed": 900,
        "timeUsedSeconds": 10, "baselineTokens": 0, "automaticModelTurns": 3, "toolFreeRepeatCount": 0}});
    std::fs::write(
        &file,
        format!("{}\n{}\n", entry(json!({"goal": null})), entry(active)),
    )
    .unwrap();
    let carried = carry_over_pi_goal(&file, NOW).unwrap();
    assert_eq!(carried.status, "paused");
    assert_eq!(carried.objective, "Finish the port");
    assert_eq!(carried.token_budget, Some(50_000));
    assert_eq!(
        (
            carried.iteration,
            carried.tokens_used,
            carried.automatic_responses
        ),
        (0, 0, 0)
    );
    assert_ne!(carried.id, "old");
    // A cleared or complete goal, and a legacy queue, are not carried.
    std::fs::write(&file, format!("{}\n", entry(json!({"goal": null})))).unwrap();
    assert_eq!(carry_over_pi_goal(&file, NOW), None);
    let complete = json!({"goal": {"id": "g", "text": "t", "status": "complete"}});
    std::fs::write(&file, format!("{}\n", entry(complete))).unwrap();
    assert_eq!(carry_over_pi_goal(&file, NOW), None);
    let queue = json!({"goal": {"id": "g", "text": "t", "status": "active"}, "queue": []});
    std::fs::write(&file, format!("{}\n", entry(queue))).unwrap();
    assert_eq!(carry_over_pi_goal(&file, NOW), None);
}
