use super::*;
use crate::ToolCall;
use crate::view::{tool_catalogue, tool_display};

#[derive(Deserialize)]
struct Case {
    name: String,
    call: ToolCall,
    kept: ToolCall,
    lines: Vec<(String, String)>,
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

/// Every spec of every row, nested ones included, with its row's key.
fn all_specs() -> Vec<(&'static str, bool, &'static KeepSpec)> {
    fn walk<'a>(
        key: &'a str,
        typed: bool,
        specs: &'a [KeepSpec],
        out: &mut Vec<(&'a str, bool, &'a KeepSpec)>,
    ) {
        for spec in specs {
            out.push((key, typed, spec));
            walk(key, typed, &spec.keep, out);
        }
    }
    let mut out = Vec::new();
    for row in &tool_catalogue().tools {
        walk(&row.key, row.kind.is_some(), &row.keep, &mut out);
    }
    out
}

/// The shared vector: what the kept call (and the raw call, which must read
/// the same) shows as lines, and what the proto keeps of an unknown/MCP
/// call's input. The doc's whole sanitize is checked in cypher-doc.
#[test]
fn kept_lines_vectors() {
    for case in cases() {
        assert_eq!(lines(&case.kept), case.lines, "{}: kept call", case.name);
        assert_eq!(lines(&case.call), case.lines, "{}: raw call", case.name);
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

/// No row keeps a forbidden field, under its kept name or any name it reads.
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
    for (row, _, spec) in all_specs() {
        for name in spec.names() {
            assert!(!forbidden_key(name), "{row}: keeps forbidden {name}");
        }
    }
}

/// Every kept string has a cap and every list a count cap (typed rows
/// document the typed fields, kept as they always were).
#[test]
fn every_kept_string_is_capped() {
    for (row, typed, spec) in all_specs() {
        if typed {
            continue;
        }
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
        assert_eq!(option.as_str().unwrap().chars().count(), 120);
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
