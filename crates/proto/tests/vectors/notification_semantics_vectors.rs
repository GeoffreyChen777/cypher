//! Shared contract vectors for unified Phase 1 notification semantics
//! (`protocol/vectors/notification-semantics-v1.json`,
//! `docs/design/notifications.md`).

use std::collections::BTreeSet;

use cypher_proto::{
    ApnsAlert, ClassifiedNotification, GOAL_ASK_PREFIX, GoalAsk,
    NOTIFICATION_PROJECT_NAME_MAX_CHARS, NOTIFICATION_SHORT_RUN_MS, NOTIFICATION_TITLE_SEPARATOR,
    NotificationEventKind, NotificationGateDecision, NotificationGateInput, NotificationItemKind,
    NotificationKind, NotificationSettings, NotificationSourceKind, NotificationTrigger,
    PermissionPromptKind, PermissionTone, RunOutcome, Schedule, SessionAsk, WorkState,
    classify_ask, classify_notification, classify_routine_run, classify_session_event,
    classify_work_state, evaluate_notification_gate, format_apns_alert, sanitize_project_name,
};
use serde::Deserialize;
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../../protocol/vectors/notification-semantics-v1.json"
    ))
    .expect("valid notification-semantics-v1.json")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventKindEntry {
    event_kind: NotificationEventKind,
    legacy_kind: NotificationKind,
    label: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClassificationCase {
    name: String,
    input: NotificationTrigger,
    expect: ClassifiedNotification,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SanitizeCase {
    name: String,
    raw: Option<String>,
    workspace: bool,
    expect: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApnsInput {
    kind: NotificationKind,
    event_kind: Option<NotificationEventKind>,
    source_kind: Option<NotificationSourceKind>,
    workspace: bool,
    project_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApnsCase {
    name: String,
    input: ApnsInput,
    expect: ApnsAlert,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GateCaseInput {
    #[serde(flatten)]
    gate: NotificationGateInput,
    settings: NotificationSettings,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GateCase {
    name: String,
    input: GateCaseInput,
    expect: NotificationGateDecision,
}

#[test]
fn notification_semantics_constants_and_enums_match_vectors() {
    let v = vectors();
    assert_eq!(v["version"], 1);
    assert_eq!(v["constants"]["shortRunMs"], NOTIFICATION_SHORT_RUN_MS);
    assert_eq!(
        v["constants"]["projectNameMaxChars"],
        NOTIFICATION_PROJECT_NAME_MAX_CHARS
    );
    assert_eq!(
        v["constants"]["titleSeparator"],
        NOTIFICATION_TITLE_SEPARATOR
    );
    assert_eq!(v["constants"]["goalAskPrefix"], GOAL_ASK_PREFIX);

    let entries: Vec<EventKindEntry> = serde_json::from_value(v["eventKinds"].clone()).unwrap();
    assert_eq!(entries.len(), NotificationEventKind::ALL.len());
    for (entry, expected_kind) in entries.iter().zip(NotificationEventKind::ALL.iter()) {
        assert_eq!(entry.event_kind, *expected_kind);
        assert_eq!(entry.legacy_kind, expected_kind.legacy_kind());
        assert_eq!(entry.label, expected_kind.label());
        assert_eq!(
            serde_json::to_value(entry.event_kind).unwrap(),
            expected_kind.as_str()
        );
    }

    let sources: Vec<NotificationSourceKind> =
        serde_json::from_value(v["sourceKinds"].clone()).unwrap();
    assert_eq!(sources, NotificationSourceKind::ALL);
    for source in &sources {
        assert_eq!(serde_json::to_value(source).unwrap(), source.as_str());
    }

    let items: Vec<NotificationItemKind> = serde_json::from_value(v["itemKinds"].clone()).unwrap();
    assert_eq!(items, NotificationItemKind::ALL);
    for item in &items {
        assert_eq!(serde_json::to_value(item).unwrap(), item.as_str());
    }
}

#[test]
fn notification_classification_vectors() {
    let v = vectors();
    let cases: Vec<ClassificationCase> =
        serde_json::from_value(v["classification"].clone()).unwrap();
    assert!(!cases.is_empty());

    let mut covered_events = BTreeSet::new();
    let mut covered_sources = BTreeSet::new();
    for case in &cases {
        let got = classify_notification(&case.input);
        assert_eq!(got, case.expect, "classification case: {}", case.name);
        assert_eq!(
            got.legacy_kind,
            got.event_kind.legacy_kind(),
            "legacy kind mismatch: {}",
            case.name
        );
        covered_events.insert(got.event_kind.as_str());
        covered_sources.insert(got.source_kind.as_str());
    }

    for kind in NotificationEventKind::ALL {
        assert!(
            covered_events.contains(kind.as_str()),
            "missing classification vector for eventKind {}",
            kind.as_str()
        );
    }
    for source in NotificationSourceKind::ALL {
        assert!(
            covered_sources.contains(source.as_str()),
            "missing classification vector for sourceKind {}",
            source.as_str()
        );
    }
}

#[test]
fn notification_project_name_sanitization_vectors() {
    let v = vectors();
    let cases: Vec<SanitizeCase> =
        serde_json::from_value(v["projectNameSanitization"].clone()).unwrap();
    assert!(!cases.is_empty());

    for case in &cases {
        let got = sanitize_project_name(case.raw.as_deref(), case.workspace);
        assert_eq!(got, case.expect, "sanitization case: {}", case.name);
        if let Some(ref sanitized) = got {
            assert!(
                sanitized.chars().count() <= NOTIFICATION_PROJECT_NAME_MAX_CHARS,
                "exceeded max chars in case: {}",
                case.name
            );
            assert!(
                !sanitized.chars().any(char::is_control),
                "control char leaked in case: {}",
                case.name
            );
            assert_eq!(
                sanitized.trim(),
                sanitized,
                "untrimmed output in case: {}",
                case.name
            );
        }
    }
}

#[test]
fn notification_apns_alert_vectors() {
    let v = vectors();
    let cases: Vec<ApnsCase> = serde_json::from_value(v["apnsAlert"].clone()).unwrap();
    assert!(!cases.is_empty());

    let mut covered_events = BTreeSet::new();
    for case in &cases {
        let got = format_apns_alert(
            case.input.kind,
            case.input.event_kind,
            case.input.source_kind,
            case.input.workspace,
            case.input.project_name.as_deref(),
        );
        assert_eq!(got, case.expect, "apnsAlert case: {}", case.name);
        assert!(
            !got.title.chars().any(char::is_control) && !got.body.chars().any(char::is_control),
            "control char in APNs alert: {}",
            case.name
        );
        if case.input.workspace
            || case
                .input
                .source_kind
                .is_some_and(NotificationSourceKind::is_workspace)
        {
            assert!(
                got.project_name.is_none(),
                "workspace alert must omit projectName: {}",
                case.name
            );
        }
        if let Some(event_kind) = case.input.event_kind {
            covered_events.insert(event_kind.as_str());
        }
    }

    for kind in NotificationEventKind::ALL {
        assert!(
            covered_events.contains(kind.as_str()),
            "missing apnsAlert vector for eventKind {}",
            kind.as_str()
        );
    }
}

#[test]
fn notification_gating_vectors() {
    let v = vectors();
    let cases: Vec<GateCase> = serde_json::from_value(v["gating"].clone()).unwrap();
    assert!(!cases.is_empty());

    for case in &cases {
        let got = evaluate_notification_gate(&case.input.gate, &case.input.settings);
        assert_eq!(got, case.expect, "gating case: {}", case.name);
    }
}

#[test]
fn convenience_helpers_align_with_proto_types() {
    let ask = SessionAsk {
        request_id: "goal:g-42".into(),
        asked_at: 100,
        permission: None,
        tone: None,
        asked_by: Some("scout".into()),
        from_chat_id: None,
        goal: Some(GoalAsk {
            goal_id: "g-42".into(),
            objective: "SECRET-OBJECTIVE".into(),
            reason: Some("SECRET-REASON".into()),
        }),
    };
    assert_eq!(classify_ask(Some(&ask)), NotificationEventKind::GoalBlocked);
    let classified = classify_session_event(
        NotificationSourceKind::Session,
        NotificationKind::Input,
        Some(&ask),
    );
    assert_eq!(classified.event_kind, NotificationEventKind::GoalBlocked);
    assert_eq!(classified.source_kind, NotificationSourceKind::Session);

    let warn_ask = SessionAsk {
        request_id: "req-9".into(),
        asked_at: 200,
        permission: Some(PermissionPromptKind::Escalate),
        tone: Some(PermissionTone::Warning),
        asked_by: None,
        from_chat_id: Some("child-1".into()),
        goal: None,
    };
    let classified_sub = classify_session_event(
        NotificationSourceKind::Session,
        NotificationKind::Input,
        Some(&warn_ask),
    );
    assert_eq!(
        classified_sub.event_kind,
        NotificationEventKind::PermissionWarning
    );
    assert_eq!(classified_sub.source_kind, NotificationSourceKind::Subagent);

    assert_eq!(
        classify_work_state(WorkState::Proposed).map(|c| c.event_kind),
        Some(NotificationEventKind::PlanProposed)
    );
    assert_eq!(
        classify_work_state(WorkState::Stopped).map(|c| c.event_kind),
        Some(NotificationEventKind::PlanStopped)
    );
    assert_eq!(classify_work_state(WorkState::Running), None);
    assert_eq!(classify_work_state(WorkState::Cancelled), None);

    assert_eq!(
        classify_routine_run(
            &Schedule::Once {
                at: "2026-12-27T09:00".into()
            },
            RunOutcome::Done
        )
        .map(|c| c.event_kind),
        Some(NotificationEventKind::Reminder)
    );
    assert_eq!(
        classify_routine_run(
            &Schedule::Once {
                at: "2026-12-27T09:00".into()
            },
            RunOutcome::Failed
        )
        .map(|c| c.event_kind),
        Some(NotificationEventKind::RoutineFailed)
    );
    assert_eq!(
        classify_routine_run(&Schedule::Interval { minutes: 30 }, RunOutcome::Done)
            .map(|c| c.event_kind),
        Some(NotificationEventKind::RoutineCompleted)
    );
    assert_eq!(
        classify_routine_run(&Schedule::Manual, RunOutcome::Skipped),
        None
    );

    // Backward-compatible settings deserialization: missing `standingRoutines`
    // defaults to `false`.
    let legacy_settings: NotificationSettings = serde_json::from_value(serde_json::json!({
        "completed": true,
        "failed": true,
        "input": true,
        "subagents": false,
        "mutedProjects": ["space-1"]
    }))
    .unwrap();
    assert!(!legacy_settings.standing_routines);
    assert_eq!(legacy_settings.muted_projects, vec!["space-1"]);
}
