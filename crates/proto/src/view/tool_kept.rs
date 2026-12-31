//! What a tool call keeps of its input in the synced chat doc, and how its
//! expanded row reads it back: one table, the `keep` column of the tool
//! catalogue (`protocol/vectors/tool-display-v1.json`,
//! docs/development/tool-kept-input.md).
//!
//! Each catalogue row lists the input fields a reader needs to understand
//! what the call did (a question and its options, a memory command and its
//! path, a routine's name and schedule), each capped on a char boundary.
//! Bulk and sensitive payloads (file contents, edit strings, env, anything
//! named like a credential) are never kept: [`forbidden_key`] filters them
//! by name, at runtime and in the tests that check the table. An MCP call
//! without a row of its own keeps a short summary of its top-level scalar
//! arguments ([`kept_args`], `kept.args` in the vector). A tool with no row
//! keeps nothing. Typed calls (`exec`, `readFile`, …) keep their typed
//! fields; their rows document those fields and cypher-doc tests that they
//! agree.

use serde::Deserialize;
use serde_json::{Map, Value};

use super::tool_catalogue::{split_tool_name, tool_catalogue, tool_display};

/// The kind of value a [`KeepSpec`] keeps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeepType {
    /// A string (capped), or a number or bool as it is.
    #[default]
    Text,
    Bool,
    Number,
    /// An array: at most `items` entries, each a capped string, a number, a
    /// bool, an object reduced by `keep`, or an object's first `text` field.
    List,
    /// An object reduced by `keep`.
    Object,
    /// An object (or a JSON string of one) reduced by the generic argument
    /// rule ([`kept_args`]).
    Args,
}

/// One kept field of a catalogue row.
#[derive(Debug, Clone, Deserialize)]
pub struct KeepSpec {
    /// The name the doc keeps it under.
    pub field: String,
    /// What the expanded row calls it.
    pub label: String,
    /// The input names it is read from, first present wins (runtimes spell
    /// the same field differently: `file_path`, `Path`, `AbsolutePath`). The
    /// kept name itself is always read first, so keeping is idempotent.
    #[serde(default)]
    pub from: Vec<String>,
    /// Char cap of a kept string (each item's, for a list), as the table
    /// writes it: a number, or the name of a shared cap (`kept.caps`).
    #[serde(default, rename = "cap")]
    pub cap_ref: Option<CapRef>,
    /// [`Self::cap_ref`] resolved to chars (set when the catalogue loads).
    #[serde(skip)]
    pub cap: Option<usize>,
    #[serde(default, rename = "type")]
    pub kind: KeepType,
    /// A list's count cap.
    #[serde(default)]
    pub items: Option<usize>,
    /// A list of objects: the field whose text stands for each item.
    #[serde(default)]
    pub text: Vec<String>,
    /// A list of objects or an object: the fields each keeps.
    #[serde(default)]
    pub keep: Vec<KeepSpec>,
}

/// A spec's cap as the table writes it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum CapRef {
    Chars(usize),
    /// A shared cap of `kept.caps` (`command`: every shell command).
    Named(String),
}

impl KeepSpec {
    /// Resolve every cap of `specs` (nested ones too) against `caps`.
    /// Panics on a name `kept.caps` lacks: the vector is shipped with the
    /// binary and checked by the tests.
    pub(crate) fn resolve_caps(
        specs: &mut [KeepSpec],
        caps: &std::collections::BTreeMap<String, usize>,
    ) {
        for spec in specs {
            spec.cap = spec.cap_ref.as_ref().map(|cap| match cap {
                CapRef::Chars(chars) => *chars,
                CapRef::Named(name) => *caps
                    .get(name)
                    .unwrap_or_else(|| panic!("kept.caps has no {name}")),
            });
            Self::resolve_caps(&mut spec.keep, caps);
        }
    }

    /// The input names this field is read from: the kept name, then `from`.
    pub fn names(&self) -> Vec<&str> {
        let mut names = vec![self.field.as_str()];
        for name in &self.from {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
        names
    }
}

/// Names never kept, matched on the key lower-cased with everything but
/// letters and digits removed (`old_string` → `oldstring`).
#[derive(Debug, Clone, Deserialize)]
pub struct ForbiddenKeys {
    pub exact: Vec<String>,
    pub contains: Vec<String>,
    pub suffix: Vec<String>,
}

/// The generic rule for an MCP call without a row of its own.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArgsRule {
    /// At most this many arguments.
    pub max_keys: usize,
    /// Char cap of each string value.
    pub cap: usize,
    /// Char budget of all kept keys and values together.
    pub total_cap: usize,
    /// A string value with no whitespace longer than this is bulk (base64,
    /// a blob) and is left out.
    pub max_unbroken: usize,
    /// A string value with no whitespace, at least this long, made of
    /// letters and digits (and `_-+=/`) with both, reads as a token and is
    /// left out.
    pub token_min: usize,
}

/// The catalogue's `kept` section.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptRules {
    /// The line an expanded row shows when the call kept nothing.
    pub none: String,
    pub forbidden: ForbiddenKeys,
    pub args: ArgsRule,
    /// Shared caps a spec names instead of a number (`command`).
    #[serde(default)]
    pub caps: std::collections::BTreeMap<String, usize>,
    /// How many chars of its detail a chip header shows whole, per width
    /// class ([`DESKTOP_HEADER`], [`COMPACT_HEADER`]). A kept line equal to
    /// the header's detail is left out of the expanded row only when the
    /// header shows that detail whole ([`header_whole`]); a client that
    /// measures its own header (iOS) uses its measurement instead, and its
    /// class's number only until it has one.
    pub header_chars: std::collections::BTreeMap<String, usize>,
}

/// The desktop's chip header (rows are built width-independent, so the
/// desktop decides by this class's char budget).
pub const DESKTOP_HEADER: &str = "desktop";
/// A phone in portrait (iOS compact width): the iOS header measures itself
/// and uses this class's budget only before its first layout.
pub const COMPACT_HEADER: &str = "compact";

impl KeptRules {
    /// The char budget of a width class's chip header (`kept.headerChars`).
    pub fn header_chars(&self, class: &str) -> usize {
        self.header_chars
            .get(class)
            .copied()
            .unwrap_or_else(|| panic!("kept.headerChars has no {class:?} width class"))
    }
}

/// One line of an expanded row: a label and its text (may span lines).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KeptLine {
    pub label: String,
    pub text: String,
}

/// A key as the forbidden rule matches it: lower-cased, letters and digits
/// only (`old_string` → `oldstring`).
pub fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// A key the doc never keeps (`kept.forbidden`): file contents, edit
/// strings, env, and anything named like a token, secret, password, key or
/// credential.
pub fn forbidden_key(key: &str) -> bool {
    let norm = normalize_key(key);
    let rules = &tool_catalogue().kept.forbidden;
    rules.exact.contains(&norm)
        || rules
            .contains
            .iter()
            .any(|word| norm.contains(word.as_str()))
        || rules
            .suffix
            .iter()
            .any(|word| norm.ends_with(word.as_str()))
}

/// `text` cut to at most `cap` chars, on a char boundary.
pub fn cap_chars(text: &str, cap: usize) -> String {
    match text.char_indices().nth(cap) {
        Some((at, _)) => text[..at].to_owned(),
        None => text.to_owned(),
    }
}

fn keep_string(text: &str, cap: Option<usize>) -> Option<Value> {
    if text.trim().is_empty() {
        return None;
    }
    Some(Value::String(match cap {
        Some(cap) => cap_chars(text, cap),
        None => text.to_owned(),
    }))
}

fn keep_scalar(value: &Value, cap: Option<usize>) -> Option<Value> {
    match value {
        Value::String(text) => keep_string(text, cap),
        Value::Number(_) | Value::Bool(_) => Some(value.clone()),
        _ => None,
    }
}

/// A key a row may not keep: forbidden, and not in the row's own `allow`
/// (the message tools' text).
pub fn blocked_key(key: &str, allow: &[String]) -> bool {
    forbidden_key(key)
        && !allow
            .iter()
            .any(|name| normalize_key(name) == normalize_key(key))
}

fn keep_value(spec: &KeepSpec, value: &Value, allow: &[String]) -> Option<Value> {
    match spec.kind {
        KeepType::Text => keep_scalar(value, spec.cap),
        KeepType::Bool => value.is_boolean().then(|| value.clone()),
        KeepType::Number => value.is_number().then(|| value.clone()),
        KeepType::List => {
            let items: Vec<Value> = value
                .as_array()?
                .iter()
                .filter_map(|item| match item {
                    Value::Object(object) if !spec.keep.is_empty() => {
                        let kept = keep_fields_allowing(&spec.keep, object, allow);
                        (!kept.is_empty()).then_some(Value::Object(kept))
                    }
                    Value::Object(object) => spec
                        .text
                        .iter()
                        .find_map(|name| object.get(name)?.as_str())
                        .and_then(|text| keep_string(text, spec.cap)),
                    other => keep_scalar(other, spec.cap),
                })
                .take(spec.items.unwrap_or(0))
                .collect();
            (!items.is_empty()).then_some(Value::Array(items))
        }
        KeepType::Object => {
            let kept = keep_fields_allowing(&spec.keep, value.as_object()?, allow);
            (!kept.is_empty()).then_some(Value::Object(kept))
        }
        KeepType::Args => kept_args(value),
    }
}

/// The fields `specs` keep of `input`, under their kept names. A spec whose
/// name (or any name it reads) is forbidden keeps nothing, whatever the
/// table says.
pub fn keep_fields(specs: &[KeepSpec], input: &Map<String, Value>) -> Map<String, Value> {
    keep_fields_allowing(specs, input, &[])
}

/// [`keep_fields`] for a row with an `allow` list: its specs may read
/// those forbidden names (and only those).
pub fn keep_fields_allowing(
    specs: &[KeepSpec],
    input: &Map<String, Value>,
    allow: &[String],
) -> Map<String, Value> {
    let mut kept = Map::new();
    for spec in specs {
        let names = spec.names();
        if names.iter().any(|name| blocked_key(name, allow)) {
            continue;
        }
        let value = names
            .iter()
            .filter_map(|name| input.get(*name))
            .find_map(|value| keep_value(spec, value, allow));
        if let Some(value) = value {
            kept.insert(spec.field.clone(), value);
        }
    }
    kept
}

/// A string that reads as a credential or a blob: no whitespace, and either
/// longer than `max_unbroken`, or at least `token_min` chars of letters,
/// digits and `_-+=/` with both letters and digits (an API key, a hash, a
/// bearer token), or a JWT (`eyJ…`).
fn token_like(text: &str, rule: &ArgsRule) -> bool {
    if text.chars().any(char::is_whitespace) {
        return false;
    }
    let len = text.chars().count();
    if len > rule.max_unbroken || text.starts_with("eyJ") {
        return true;
    }
    len >= rule.token_min
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-+=/".contains(c))
        && text.chars().any(|c| c.is_ascii_digit())
        && text.chars().any(|c| c.is_ascii_alphabetic())
}

/// The generic rule (`kept.args`) for an MCP call without a row: its
/// top-level scalar arguments, in key order, forbidden names and
/// token-looking or bulk strings left out, each string capped, at most
/// `maxKeys` of them within `totalCap` chars. A JSON string of an object is
/// read as that object. `None` when nothing is left.
pub fn kept_args(value: &Value) -> Option<Value> {
    let parsed;
    let object = match value {
        Value::Object(object) => object,
        Value::String(text) => {
            parsed = serde_json::from_str::<Value>(text).ok()?;
            parsed.as_object()?
        }
        _ => return None,
    };
    let rule = &tool_catalogue().kept.args;
    let mut keys: Vec<&String> = object.keys().collect();
    keys.sort();
    let mut kept = Map::new();
    let mut used = 0usize;
    for key in keys {
        if kept.len() == rule.max_keys {
            break;
        }
        if forbidden_key(key) {
            continue;
        }
        let value = match &object[key] {
            Value::String(text) if text.trim().is_empty() || token_like(text, rule) => continue,
            Value::String(text) => Value::String(cap_chars(text, rule.cap)),
            value @ (Value::Number(_) | Value::Bool(_)) => value.clone(),
            _ => continue,
        };
        let size = key.chars().count() + scalar_text(&value).chars().count();
        if used + size > rule.total_cap {
            break;
        }
        used += size;
        kept.insert(key.clone(), value);
    }
    (!kept.is_empty()).then_some(Value::Object(kept))
}

/// What a call keeps of its input in the doc (`Unknown` and `Mcp` calls;
/// typed calls keep their typed fields): its row's `keep` fields, or for an
/// MCP call without a row the generic argument summary, else nothing.
pub fn kept_input(call: &crate::ToolCall) -> Option<Value> {
    use crate::ToolCall;
    if super::desktop_tool_kind(call).is_some()
        && let ToolCall::Unknown { input, .. } = call
    {
        return input.as_ref().map(super::desktop_safe_input);
    }
    match call {
        ToolCall::Mcp { input, .. } => input.as_ref().and_then(kept_args),
        ToolCall::Unknown { name, input } => {
            let input = input.as_ref()?;
            match tool_display(call).tool_row() {
                Some(row) => {
                    let kept = keep_fields_allowing(&row.keep, input.as_object()?, &row.allow);
                    (!kept.is_empty()).then_some(Value::Object(kept))
                }
                None if split_tool_name(name).2 => kept_args(input),
                None => None,
            }
        }
        _ => None,
    }
}

/// A typed call as the doc keeps it, as far as its row caps a typed field
/// (`exec`'s command, `kept.caps.command`): each capped text field of the
/// row cut on a char boundary. Other typed fields are kept as they are; a
/// call whose row caps nothing comes back unchanged. `Unknown` and `Mcp`
/// calls keep [`kept_input`] instead.
pub fn kept_typed(call: &crate::ToolCall) -> crate::ToolCall {
    use crate::ToolCall;
    if matches!(call, ToolCall::Unknown { .. } | ToolCall::Mcp { .. }) {
        return call.clone();
    }
    let Some(row) = tool_display(call).tool_row() else {
        return call.clone();
    };
    let capped: Vec<(&str, usize)> = row
        .keep
        .iter()
        .filter(|spec| spec.kind == KeepType::Text)
        .filter_map(|spec| Some((spec.field.as_str(), spec.cap?)))
        .collect();
    if capped.is_empty() {
        return call.clone();
    }
    let Ok(Value::Object(mut object)) = serde_json::to_value(call) else {
        return call.clone();
    };
    let mut changed = false;
    for (field, cap) in capped {
        if let Some(Value::String(text)) = object.get_mut(field)
            && text.chars().count() > cap
        {
            *text = cap_chars(text, cap);
            changed = true;
        }
    }
    if !changed {
        return call.clone();
    }
    serde_json::from_value(Value::Object(object)).unwrap_or_else(|_| call.clone())
}

/// A kept scalar as a line reads it: text as is, `yes`/`no`, a number as
/// JSON writes it.
pub fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "yes".into(),
        Value::Bool(false) => "no".into(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

fn args_lines(value: &Value, lines: &mut Vec<KeptLine>) {
    let Some(object) = value.as_object() else {
        return;
    };
    let mut keys: Vec<&String> = object.keys().collect();
    keys.sort();
    for key in keys {
        let text = scalar_text(&object[key]);
        if !text.is_empty() {
            lines.push(KeptLine {
                label: key.clone(),
                text,
            });
        }
    }
}

fn spec_lines(specs: &[KeepSpec], object: &Map<String, Value>, lines: &mut Vec<KeptLine>) {
    for spec in specs {
        let Some(value) = object.get(&spec.field) else {
            continue;
        };
        let line = |text: String| KeptLine {
            label: spec.label.clone(),
            text,
        };
        match (spec.kind, value) {
            (KeepType::Args, value) => args_lines(value, lines),
            (KeepType::Object, Value::Object(inner)) => spec_lines(&spec.keep, inner, lines),
            (KeepType::List, Value::Array(items)) if !spec.keep.is_empty() => {
                for item in items {
                    if let Value::Object(inner) = item {
                        spec_lines(&spec.keep, inner, lines);
                    }
                }
            }
            (KeepType::List, Value::Array(items)) => {
                let texts: Vec<String> = items
                    .iter()
                    .filter_map(|item| match item {
                        Value::Object(object) if !spec.text.is_empty() => spec
                            .text
                            .iter()
                            .find_map(|name| object.get(name)?.as_str())
                            .map(str::to_owned),
                        other => Some(scalar_text(other)),
                    })
                    .filter(|text| !text.is_empty())
                    .collect();
                if !texts.is_empty() {
                    lines.push(line(texts.join("\n")));
                }
            }
            (_, value) => {
                let text = scalar_text(value);
                if !text.is_empty() {
                    lines.push(line(text));
                }
            }
        }
    }
}

/// The lines an expanded row shows for a call (`Unknown` and `Mcp`; typed
/// calls show their typed fields as they always did): what [`kept_input`]
/// keeps of it — so a call read before it was sanitized shows the same,
/// and never more — each field as `label` + text in its row's order, a list
/// one item per line, an object or a list of objects as its own fields'
/// lines, MCP arguments by name in key order. Empty when the call kept
/// nothing; the row then shows [`kept_none_line`].
pub fn kept_lines(call: &crate::ToolCall) -> Vec<KeptLine> {
    use crate::ToolCall;
    let mut lines = Vec::new();
    let kept = kept_input(call);
    match call {
        ToolCall::Mcp { server, tool, .. } => {
            let mut object = Map::new();
            object.insert("server".into(), Value::String(server.clone()));
            object.insert("tool".into(), Value::String(tool.clone()));
            if let Some(kept) = kept {
                object.insert("input".into(), kept);
            }
            if let Some(row) = tool_display(call).tool_row() {
                spec_lines(&row.keep, &object, &mut lines);
            }
        }
        ToolCall::Unknown { .. } => match (tool_display(call).tool_row(), kept) {
            (Some(row), Some(Value::Object(object))) => spec_lines(&row.keep, &object, &mut lines),
            (None, Some(kept)) => args_lines(&kept, &mut lines),
            _ => {}
        },
        _ => {}
    }
    lines
}

/// What a typed call's expanded row shows (`exec`, `readFile`, `search`, …;
/// `None` for an unknown or MCP call, whose row shows [`kept_lines`]): its
/// typed fields as one text, the command, the path, "pattern in path", the
/// URL, the query, or the plan's items one per line (`[x] ` done, `[ ] `
/// not). A write's content and a fetch's prompt follow on their own lines
/// when a live call still has them; the doc never keeps them. Both clients
/// draw it (desktop `rows/tools.rs` `call_block`, iOS
/// `RenderToolCall.typedText`), unless the chip header already shows it
/// whole ([`header_shows`]).
pub fn typed_text(call: &crate::ToolCall) -> Option<String> {
    use crate::ToolCall;
    Some(match call {
        ToolCall::Exec { command } => command.clone(),
        ToolCall::ReadFile { path } => path.clone(),
        ToolCall::WriteFile { path, content } => match content {
            Some(content) => format!("{path}\n{content}"),
            None => path.clone(),
        },
        ToolCall::EditFile { path, .. } => path.clone(),
        ToolCall::ApplyPatch { path } => path.clone().unwrap_or_else(|| "workspace".into()),
        ToolCall::Search { pattern, path } => match path {
            Some(path) => format!("{pattern} in {path}"),
            None => pattern.clone(),
        },
        ToolCall::Glob { pattern } => pattern.clone(),
        ToolCall::WebFetch { url, prompt } => match prompt {
            Some(prompt) => format!("{url}\n{prompt}"),
            None => url.clone(),
        },
        ToolCall::WebSearch { query } => query.clone(),
        ToolCall::Todo { items } => items
            .iter()
            .map(|i| format!("{} {}", if i.done { "[x]" } else { "[ ]" }, i.text))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    })
}

/// Whether a chip header with room for `chars` chars of its detail shows
/// the detail ([`super::tool_chip_content`]) whole, uncut by its ellipsis.
/// A client that does not measure its header passes its width class's
/// budget ([`KeptRules::header_chars`]).
pub fn header_whole(call: &crate::ToolCall, chars: usize) -> bool {
    let (_, detail) = super::tool_chip_content(call);
    let detail = detail.trim();
    !detail.is_empty() && detail.chars().count() <= chars
}

/// Whether the chip header already shows `text`: it equals the header's
/// detail and the header shows that detail whole (`whole`: the client's
/// own measurement, or [`header_whole`] at its budget), or it is the text
/// that heads the label ([`super::label_head`]: `linear · MCP tool`). An
/// expanded row does not show such a value again; a detail the header cuts
/// stays.
pub fn header_shows(call: &crate::ToolCall, text: &str, whole: bool) -> bool {
    let (_, detail) = super::tool_chip_content(call);
    let detail = detail.trim();
    (whole && !detail.is_empty() && text == detail)
        || super::label_head(call).is_some_and(|head| head == text)
}

/// The lines an expanded row shows: [`kept_lines`] without the one the
/// chip header already shows whole ([`header_shows`]; `whole` says whether
/// the header shows its detail uncut at this width). Empty with a
/// non-empty [`kept_lines`] means the header said it all: the row has no
/// input block (not the [`kept_none_line`]).
pub fn shown_lines(call: &crate::ToolCall, whole: bool) -> Vec<KeptLine> {
    let mut lines = kept_lines(call);
    lines.retain(|line| !header_shows(call, &line.text, whole));
    lines
}

/// The line an expanded row shows when its call kept nothing.
pub fn kept_none_line() -> &'static str {
    tool_catalogue().kept.none.as_str()
}

#[cfg(test)]
mod tests;
