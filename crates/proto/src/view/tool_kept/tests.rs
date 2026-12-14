use std::collections::BTreeMap;

use super::*;
use crate::ToolCall;
use crate::view::{tool_catalogue, tool_display};

#[derive(Deserialize)]
struct Case {
    name: String,
    call: ToolCall,
    kept: ToolCall,
    lines: Vec<(String, String)>,
    /// The lines the expanded row shows (`shown_lines`) per header width
    /// class (`kept.headerChars`), when some header already shows one of
    /// `lines` whole; absent, all of `lines` at every width.
    #[serde(default)]
    shown: Option<BTreeMap<String, Vec<(String, String)>>>,
    /// A typed call's expanded text ([`typed_text`]); absent for the rest.
    #[serde(default)]
    typed: Option<String>,
}

#[derive(Deserialize)]
struct Vector {
    cases: Vec<Case>,
}

pub(crate) const KEPT_INPUT_JSON: &str =
    include_str!("../../../../../protocol/vectors/tool-kept-input-v1.json");

fn cases() -> Vec<Case> {
    serde_json::from_str::<Vector>(KEPT_INPUT_JSON)
        .expect("protocol/vectors/tool-kept-input-v1.json parses")
        .cases
}

fn lines(call: &ToolCall) -> Vec<(String, String)> {
    kept_lines(call)
        .into_iter()
        .map(|line| (line.label, line.text))
        .collect()
}

/// What the expanded row shows on a header of `class`'s budget.
fn shown(call: &ToolCall, class: &str) -> Vec<(String, String)> {
    let whole = header_whole(call, tool_catalogue().kept.header_chars(class));
    shown_lines(call, whole)
        .into_iter()
        .map(|line| (line.label, line.text))
        .collect()
}

/// Every spec of every row, nested ones included, with its row.
fn all_specs() -> Vec<(&'static crate::view::ToolRow, &'static KeepSpec)> {
    fn walk<'a>(
        row: &'a crate::view::ToolRow,
        specs: &'a [KeepSpec],
        out: &mut Vec<(&'a crate::view::ToolRow, &'a KeepSpec)>,
    ) {
        for spec in specs {
            out.push((row, spec));
            walk(row, &spec.keep, out);
        }
    }
    let mut out = Vec::new();
    for row in &tool_catalogue().tools {
        walk(row, &row.keep, &mut out);
    }
    out
}

/// A typed call's row opens onto its typed fields as one text, the rule both
/// clients draw (`typed` in the shared vector; iOS `ToolKeptInputTests`);
/// every typed case names it, and no other case has one.
#[test]
fn typed_text_vectors() {
    let mut typed = 0;
    for case in cases() {
        assert_eq!(typed_text(&case.kept), case.typed, "{}", case.name);
        typed += usize::from(case.typed.is_some());
    }
    assert!(typed >= 6, "{typed} typed cases");
}

/// The shared vector: what the kept call (and the raw call, which must read
/// the same) shows as lines, and what the proto keeps of an unknown/MCP
/// call's input. The doc's whole sanitize is checked in cypher-doc.
#[test]
fn kept_lines_vectors() {
    for case in cases() {
        assert_eq!(lines(&case.kept), case.lines, "{}: kept call", case.name);
        assert_eq!(lines(&case.call), case.lines, "{}: raw call", case.name);
        let classes = &tool_catalogue().kept.header_chars;
        if let Some(shown) = &case.shown {
            assert!(
                shown.keys().eq(classes.keys()),
                "{}: `shown` names every width class of kept.headerChars",
                case.name
            );
        }
        for class in classes.keys() {
            let want_shown = case
                .shown
                .as_ref()
                .map_or_else(|| case.lines.clone(), |shown| shown[class].clone());
            assert_eq!(
                shown(&case.kept, class),
                want_shown,
                "{}: shown at {class}",
                case.name
            );
            assert_eq!(
                shown(&case.call, class),
                want_shown,
                "{}: raw shown at {class}",
                case.name
            );
        }
        let want = match &case.kept {
            ToolCall::Unknown { input, .. } | ToolCall::Mcp { input, .. } => input.clone(),
            _ => continue,
        };
        assert_eq!(kept_input(&case.call), want, "{}", case.name);
        // Keeping is idempotent, and the kept call is named by the same row.
        assert_eq!(kept_input(&case.kept), want, "{}: idempotent", case.name);
        assert_eq!(
            tool_display(&case.kept).row,
            tool_display(&case.call).row,
            "{}: same row",
            case.name
        );
    }
}

/// No row keeps a forbidden field, under its kept name or any name it reads,
/// unless the row names it in its own `allow`: only the two message tools do,
/// only for `content` (their message text), and only capped short.
#[test]
fn no_row_keeps_a_forbidden_field() {
    for name in [
        "content",
        "old_string",
        "new_string",
        "oldString",
        "file_text",
        "env",
        "token",
        "GITHUB_TOKEN",
        "accessToken",
        "secret",
        "client_secret",
        "password",
        "passwd",
        "apiKey",
        "api_key",
        "private_key",
        "ssh_key",
        "credentials",
        "Authorization",
        "edits",
        "Replacement",
    ] {
        assert!(forbidden_key(name), "{name} is forbidden");
    }
    for name in ["path", "query", "question", "agent", "keyword", "title"] {
        assert!(!forbidden_key(name), "{name} is allowed");
    }
    for (row, spec) in all_specs() {
        for name in spec.names() {
            if !forbidden_key(name) {
                continue;
            }
            assert!(
                !blocked_key(name, &row.allow),
                "{}: keeps forbidden {name}",
                row.key
            );
            // An allowed forbidden name is short text, never bulk.
            assert_eq!(spec.kind, KeepType::Text, "{}.{}", row.key, spec.field);
            assert!(
                spec.cap.is_some_and(|cap| cap <= 200),
                "{}.{}: an allowed forbidden name is capped at 200",
                row.key,
                spec.field
            );
        }
    }
    // The allowance is narrow and explicit: these two rows, this one name.
    let allowing: Vec<(&str, &[String])> = tool_catalogue()
        .tools
        .iter()
        .filter(|row| !row.allow.is_empty())
        .map(|row| (row.key.as_str(), row.allow.as_slice()))
        .collect();
    let content = ["content".to_owned()];
    assert_eq!(
        allowing,
        vec![
            ("send_message", &content[..]),
            ("reply_message", &content[..])
        ]
    );
    // `content` stays forbidden for everyone else, at runtime too: a spec
    // reading it keeps nothing without the row's allowance.
    let mut spec: KeepSpec = serde_json::from_value(
        serde_json::json!({"field": "content", "label": "Text", "cap": 200}),
    )
    .unwrap();
    spec.cap = Some(200);
    let input = serde_json::json!({ "content": "hello" });
    let input = input.as_object().unwrap();
    assert!(keep_fields(std::slice::from_ref(&spec), input).is_empty());
    assert_eq!(
        keep_fields_allowing(std::slice::from_ref(&spec), input, &content)["content"],
        "hello"
    );
    for name in ["Write", "write_file", "Edit", "mcp__cypher__memory"] {
        let call = ToolCall::Unknown {
            name: name.into(),
            input: Some(serde_json::json!({
                "command": "create", "path": "/p", "content": "secret body", "Content": "x"
            })),
        };
        let kept = kept_input(&call).unwrap_or_default();
        assert!(kept.get("content").is_none(), "{name} keeps no content");
        assert!(kept.get("Content").is_none(), "{name} keeps no Content");
    }
}

/// One cap for every shell command: each `command` row (typed `exec`,
/// Claude's `Bash`) caps its command by the shared `kept.caps.command`.
#[test]
fn every_command_shares_one_cap() {
    let cap = tool_catalogue().kept.caps["command"];
    let rows: Vec<&str> = tool_catalogue()
        .tools
        .iter()
        .filter(|row| row.group == "command")
        .map(|row| {
            let spec = row
                .keep
                .iter()
                .find(|spec| spec.field == "command")
                .unwrap_or_else(|| panic!("{}: keeps its command", row.key));
            assert_eq!(
                spec.cap_ref,
                Some(CapRef::Named("command".into())),
                "{}: names the shared cap",
                row.key
            );
            assert_eq!(spec.cap, Some(cap), "{}", row.key);
            row.key.as_str()
        })
        .collect();
    assert_eq!(rows, vec!["exec", "bash"]);
    // Both cut at the same length, on a char boundary.
    let long = format!("echo {}", "é".repeat(cap + 50));
    let typed = kept_typed(&ToolCall::Exec {
        command: long.clone(),
    });
    let ToolCall::Exec { command } = &typed else {
        panic!("exec")
    };
    assert_eq!(command.chars().count(), cap);
    assert_eq!(kept_typed(&typed), typed, "idempotent");
    let bash = kept_input(&ToolCall::Unknown {
        name: "Bash".into(),
        input: Some(serde_json::json!({ "command": long })),
    })
    .expect("kept");
    assert_eq!(bash["command"].as_str(), Some(command.as_str()));
}

/// The header shows a value only when it is its detail and the header shows
/// that detail whole at this width; a detail the header cuts (longer than
/// the width class's budget) stays in the expansion. Each class's boundary
/// is exact, and the phone's budget is the smaller one.
#[test]
fn header_shows_only_equal_details_it_shows_whole() {
    let rules = &tool_catalogue().kept;
    let desktop = rules.header_chars(DESKTOP_HEADER);
    let compact = rules.header_chars(COMPACT_HEADER);
    assert!(
        compact < desktop,
        "a phone's header shows fewer chars than the desktop's"
    );
    assert_eq!(
        rules.header_chars.keys().collect::<Vec<_>>(),
        [COMPACT_HEADER, DESKTOP_HEADER]
    );
    let edit = |path: &str| ToolCall::Unknown {
        name: "Edit".into(),
        input: Some(serde_json::json!({ "file_path": path })),
    };
    let short = "/w/a.rs";
    for chars in [compact, desktop] {
        assert!(header_whole(&edit(short), chars));
        assert!(shown_lines(&edit(short), header_whole(&edit(short), chars)).is_empty());
    }
    assert!(header_shows(&edit(short), short, true));
    assert!(!kept_lines(&edit(short)).is_empty());
    // A header that cuts its detail shows nothing whole.
    assert!(!header_shows(&edit(short), short, false));
    assert_eq!(shown_lines(&edit(short), false).len(), 1);
    for chars in [compact, desktop] {
        let fits = format!("/{}", "d".repeat(chars - 1));
        let cut = format!("/{}", "d".repeat(chars));
        assert!(header_whole(&edit(&fits), chars), "{chars}: fits");
        assert!(!header_whole(&edit(&cut), chars), "{chars}: cut");
        assert_eq!(shown_lines(&edit(&cut), false).len(), 1);
    }
    // Between the two budgets: whole on the desktop, cut on the phone.
    let middle = format!("/{}", "d".repeat(compact + 5));
    assert!(header_whole(&edit(&middle), desktop));
    assert!(!header_whole(&edit(&middle), compact));
    // Typed calls too: a short one-line command is the header.
    let exec = ToolCall::Exec {
        command: "ls -la".into(),
    };
    assert!(header_shows(&exec, "ls -la", true));
    assert!(!header_shows(&exec, "ls", true));
    // No detail, nothing whole.
    let none = ToolCall::Unknown {
        name: "list_projects".into(),
        input: None,
    };
    assert!(!header_whole(&none, desktop));
}

/// Every kept string has a cap and every list a count cap (typed rows
/// document the typed fields, kept as they always were).
#[test]
fn every_kept_string_is_capped() {
    for (row, spec) in all_specs() {
        if row.kind.is_some() {
            continue;
        }
        let row = row.key.as_str();
        match spec.kind {
            KeepType::Text => assert!(spec.cap.is_some(), "{row}.{}: no cap", spec.field),
            KeepType::List => {
                assert!(spec.items.is_some(), "{row}.{}: no count cap", spec.field);
                assert!(
                    spec.cap.is_some() || !spec.keep.is_empty(),
                    "{row}.{}: no item cap",
                    spec.field
                );
            }
            KeepType::Object => assert!(!spec.keep.is_empty(), "{row}.{}", spec.field),
            KeepType::Bool | KeepType::Number | KeepType::Args => {}
        }
        assert!(!spec.label.is_empty(), "{row}.{}: label", spec.field);
    }
}

/// The chip's detail field is always one of its row's kept fields.
#[test]
fn every_detail_field_is_kept() {
    for row in &tool_catalogue().tools {
        let Some(detail) = row.detail.as_deref() else {
            continue;
        };
        assert!(
            row.keep.iter().any(|spec| spec.field == detail),
            "{}: detail {detail} is not kept",
            row.key
        );
    }
}

/// A row's kept names are distinct, so no field shadows another.
#[test]
fn kept_names_are_distinct() {
    for row in &tool_catalogue().tools {
        let mut seen = std::collections::HashSet::new();
        for spec in &row.keep {
            assert!(
                seen.insert(&spec.field),
                "{}: {} twice",
                row.key,
                spec.field
            );
        }
    }
}

/// Caps cut on a char boundary: multi-byte chars at the cut stay whole.
#[test]
fn caps_cut_on_char_boundaries() {
    assert_eq!(cap_chars("héllo", 2), "hé");
    assert_eq!(cap_chars("🙂🙂🙂", 2), "🙂🙂");
    assert_eq!(cap_chars("ab", 5), "ab");
    assert_eq!(cap_chars("", 3), "");
    let long = format!("{}🙂🙂", "é".repeat(299));
    let call = ToolCall::Unknown {
        name: "memory".into(),
        input: Some(serde_json::json!({ "command": "view", "path": long })),
    };
    let kept = kept_input(&call).expect("kept");
    let path = kept["path"].as_str().expect("path");
    assert_eq!(path.chars().count(), 300);
    assert!(path.ends_with('🙂'));
    // A list: count cap and per-item cap.
    let options: Vec<String> = (0..12).map(|n| format!("{n}{}", "ü".repeat(200))).collect();
    let call = ToolCall::Unknown {
        name: "ask_user".into(),
        input: Some(serde_json::json!({ "question": "q", "options": options })),
    };
    let kept = kept_input(&call).expect("kept");
    let options = kept["options"].as_array().expect("options");
    assert_eq!(options.len(), 8);
    for option in options {
        assert_eq!(option.as_str().unwrap().chars().count(), 80);
    }
}

/// The generic MCP rule stays within its key count and char budget.
#[test]
fn mcp_args_stay_within_their_budget() {
    let rule = &tool_catalogue().kept.args;
    let mut input = serde_json::Map::new();
    for n in 0..20 {
        input.insert(format!("field{n:02}"), Value::String("word ".repeat(60)));
    }
    let kept = kept_args(&Value::Object(input)).expect("kept");
    let kept = kept.as_object().unwrap();
    assert!(kept.len() <= rule.max_keys);
    let size: usize = kept
        .iter()
        .map(|(k, v)| k.chars().count() + scalar_text(v).chars().count())
        .sum();
    assert!(size <= rule.total_cap, "{size}");
    for value in kept.values() {
        assert!(value.as_str().unwrap().chars().count() <= rule.cap);
    }
    // A long unbroken string (base64, a blob) is bulk.
    let blob = "QUJD".repeat(100);
    assert_eq!(kept_args(&serde_json::json!({ "x": blob })), None);
    // Nested values never ride.
    assert_eq!(
        kept_args(&serde_json::json!({ "a": { "b": 1 }, "c": [1] })),
        None
    );
}

/// Every row resolves its own kept call to itself: a call the doc kept is
/// named, iconed and counted as the call was.
#[test]
fn every_row_keeps_what_names_it() {
    for row in &tool_catalogue().tools {
        if row.kind.is_some() {
            continue;
        }
        for name in &row.names {
            let mut input = serde_json::Map::new();
            if let Some(command) = row.commands.first() {
                input.insert("command".into(), Value::String(command.clone()));
            }
            for spec in &row.keep {
                let value = match spec.kind {
                    KeepType::Bool => Value::Bool(true),
                    KeepType::Number => serde_json::json!(3),
                    KeepType::List => serde_json::json!(["x"]),
                    KeepType::Object | KeepType::Args => serde_json::json!({ "kind": "daily" }),
                    KeepType::Text => Value::String(format!("{} value", spec.field)),
                };
                input.entry(spec.field.clone()).or_insert(value);
            }
            let call = ToolCall::Unknown {
                name: name.clone(),
                input: Some(Value::Object(input)),
            };
            let kept = ToolCall::Unknown {
                name: name.clone(),
                input: kept_input(&call),
            };
            assert_eq!(
                tool_display(&kept).row,
                Some(row.key.as_str()),
                "{name} ({})",
                row.key
            );
            if !row.keep.is_empty() {
                assert!(!kept_lines(&kept).is_empty(), "{name}: shows its fields");
            }
        }
    }
}
