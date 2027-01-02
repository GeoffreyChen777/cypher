//! The tool catalogue: how every tool call is named, drawn and counted, read
//! from `protocol/vectors/tool-display-v1.json` so desktop, terminal and iOS
//! show one name per tool (docs/development/tool-catalogue.md).
//!
//! A call resolves to a row by its kind (typed calls) or its name (`unknown`
//! calls, Cypher's MCP prefixes stripped first); a name no row has is
//! humanised ([`humanize_tool_name`]) so no chip ever shows a raw snake_case
//! name.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use serde::Deserialize;

/// One `icons` row: an icon id, the desktop SVG's base name and the SF Symbol.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolIcon {
    pub id: String,
    pub desktop: String,
    pub sf_symbol: String,
}

/// One `groups` row: a summary segment, `verb` + `one`/`many` (`{n}` the
/// count) and its canonical `icon` id for compact icon-strip headers.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolGroup {
    pub id: String,
    pub verb: String,
    pub one: String,
    pub many: String,
    pub icon: String,
    #[serde(default)]
    pub distinct_by: Option<String>,
}

/// One `tools` row.
#[derive(Debug, Clone, Deserialize)]
pub struct ToolRow {
    pub key: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub label: Option<String>,
    pub icon: String,
    #[serde(default)]
    pub detail: Option<String>,
    /// A kept input field whose text heads the label: the chip reads
    /// `<that field> · <label>` when the call carries it, else `<label>`
    /// (an unresolved `call_mcp_tool`: `linear · MCP tool`).
    #[serde(default, rename = "labelWith")]
    pub label_with: Option<String>,
    pub group: String,
    #[serde(default)]
    pub runtimes: Vec<String>,
    /// The input fields a call of this row keeps in the synced chat doc, in
    /// the order its expanded row shows them (tool_kept.rs).
    #[serde(default)]
    pub keep: Vec<crate::view::KeepSpec>,
    /// Forbidden names (`kept.forbidden`) this row's specs may still read:
    /// a narrow, explicit exception (the message tools' capped text).
    #[serde(default)]
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FallbackCase {
    pub name: String,
    pub label: String,
    pub detail: String,
    pub icon: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ToolFallback {
    pub icon: String,
    pub group: String,
    pub label: String,
    #[serde(default)]
    pub cases: Vec<FallbackCase>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ToolCatalogue {
    pub icons: Vec<ToolIcon>,
    pub groups: Vec<ToolGroup>,
    pub tools: Vec<ToolRow>,
    pub fallback: ToolFallback,
    pub kept: crate::view::KeptRules,
}

/// The vector, as shipped.
pub const TOOL_DISPLAY_JSON: &str =
    include_str!("../../../../protocol/vectors/tool-display-v1.json");

static CATALOGUE: LazyLock<ToolCatalogue> = LazyLock::new(|| {
    let mut catalogue: ToolCatalogue = serde_json::from_str(TOOL_DISPLAY_JSON)
        .expect("protocol/vectors/tool-display-v1.json parses");
    let caps = catalogue.kept.caps.clone();
    for row in &mut catalogue.tools {
        crate::view::KeepSpec::resolve_caps(&mut row.keep, &caps);
    }
    catalogue
});

/// The catalogue every viewport names tools from.
pub fn tool_catalogue() -> &'static ToolCatalogue {
    &CATALOGUE
}

/// What a call shows as: its row (if one matched), label, icon id, summary
/// group, and the MCP server its name carried (`mcp__<server>__<tool>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDisplay {
    pub row: Option<&'static str>,
    pub label: &'static str,
    pub icon: &'static str,
    pub group: &'static str,
    pub server: Option<String>,
}

impl ToolDisplay {
    /// The catalogue row this call matched.
    pub fn tool_row(&self) -> Option<&'static ToolRow> {
        let key = self.row?;
        tool_catalogue().tools.iter().find(|row| row.key == key)
    }
}

/// The icon row for an id (the fallback's when the id is not listed).
pub fn tool_icon(id: &str) -> &'static ToolIcon {
    let catalogue = tool_catalogue();
    catalogue
        .icons
        .iter()
        .find(|icon| icon.id == id)
        .or_else(|| {
            catalogue
                .icons
                .iter()
                .find(|icon| icon.id == catalogue.fallback.icon)
        })
        .expect("the fallback icon is listed")
}

/// A label made at runtime (a humanised name) kept for the life of the
/// process, so every label is `&'static str` like the rows'. Bounded by the
/// tool names a process ever sees.
fn intern(label: String) -> &'static str {
    static INTERNED: LazyLock<Mutex<HashMap<String, &'static str>>> =
        LazyLock::new(Default::default);
    let mut interned = INTERNED.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(label) = interned.get(&label) {
        return label;
    }
    let leaked: &'static str = Box::leak(label.clone().into_boxed_str());
    interned.insert(label, leaked);
    leaked
}

/// The serde tag of a call's kind (crate::ToolCall).
pub fn tool_kind_tag(call: &crate::ToolCall) -> &'static str {
    use crate::ToolCall;
    match call {
        ToolCall::Exec { .. } => "exec",
        ToolCall::ReadFile { .. } => "readFile",
        ToolCall::WriteFile { .. } => "writeFile",
        ToolCall::EditFile { .. } => "editFile",
        ToolCall::ApplyPatch { .. } => "applyPatch",
        ToolCall::Search { .. } => "search",
        ToolCall::Glob { .. } => "glob",
        ToolCall::WebFetch { .. } => "webFetch",
        ToolCall::WebSearch { .. } => "webSearch",
        ToolCall::Todo { .. } => "todo",
        ToolCall::Mcp { .. } => "mcp",
        ToolCall::Unknown { .. } => "unknown",
    }
}

/// A tool name as words: separators (`_ - . / :` and spaces) and camelCase
/// boundaries split it, every word lower-case, the first letter upper-case;
/// `Tool` when nothing is left. Never contains `_`.
pub fn humanize_tool_name(name: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for chunk in name.split(|c: char| !c.is_alphanumeric()) {
        let chars: Vec<char> = chunk.chars().collect();
        let mut word = String::new();
        for (ix, &c) in chars.iter().enumerate() {
            if ix > 0 && c.is_uppercase() {
                let prev = chars[ix - 1];
                let next_lower = chars.get(ix + 1).is_some_and(|n| n.is_lowercase());
                if prev.is_lowercase() || prev.is_numeric() || (prev.is_uppercase() && next_lower) {
                    words.push(std::mem::take(&mut word));
                }
            }
            word.push(c);
        }
        if !word.is_empty() {
            words.push(word);
        }
    }
    let text = words
        .into_iter()
        .filter(|word| !word.is_empty())
        .map(|word| word.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => tool_catalogue().fallback.label.clone(),
    }
}

/// A tool name with Cypher's and MCP's prefixes taken off: `(name, server,
/// via_mcp)`. `mcp__<server>__<tool>` keeps the server; Cypher's own server
/// (`mcp__cypher__`, `mcp_cypher-antigravity_cypher_`, `mcp_cypher_`) is not
/// named; any other `mcp_` prefix (agy's form for a server the run did not
/// configure) is stripped whole.
pub fn split_tool_name(name: &str) -> (&str, Option<&str>, bool) {
    for own in [
        "mcp__cypher__",
        "mcp_cypher-antigravity_cypher_",
        "mcp_cypher_",
    ] {
        if let Some(rest) = name.strip_prefix(own)
            && !rest.is_empty()
        {
            return (rest, None, false);
        }
    }
    if let Some(rest) = name.strip_prefix("mcp__") {
        return match rest.split_once("__") {
            Some((server, tool)) if !server.is_empty() && !tool.is_empty() => {
                (tool, Some(server), true)
            }
            _ => (rest, None, true),
        };
    }
    if let Some(rest) = name.strip_prefix("mcp_")
        && !rest.is_empty()
    {
        return (rest, None, true);
    }
    (name, None, false)
}

/// The row an `unknown` call's (stripped) name matches: by name, a `memory`
/// call by its `command` too (a row without `commands` takes the rest).
fn row_for_name(name: &str, command: Option<&str>) -> Option<&'static ToolRow> {
    let rows = || {
        tool_catalogue()
            .tools
            .iter()
            .filter(move |row| row.kind.is_none() && row.names.iter().any(|n| n == name))
    };
    rows()
        .find(|row| command.is_some_and(|c| row.commands.iter().any(|rc| rc == c)))
        .or_else(|| rows().find(|row| row.commands.is_empty()))
}

/// How a call shows: [`ToolDisplay`] from its row, or the fallback.
pub fn tool_display(call: &crate::ToolCall) -> ToolDisplay {
    use crate::ToolCall;
    let catalogue = tool_catalogue();
    let from_row =
        |row: &'static ToolRow, label: &'static str, server: Option<String>| ToolDisplay {
            row: Some(row.key.as_str()),
            label,
            icon: row.icon.as_str(),
            group: row.group.as_str(),
            server,
        };
    let fallback = |label: &'static str, icon: &'static str, server: Option<String>| ToolDisplay {
        row: None,
        label,
        icon,
        group: catalogue.fallback.group.as_str(),
        server,
    };
    match call {
        ToolCall::Unknown { name, input } => {
            let (bare, server, via_mcp) = split_tool_name(name);
            let command = input
                .as_ref()
                .and_then(|input| input.get("command"))
                .and_then(serde_json::Value::as_str);
            if let Some(row) = row_for_name(bare, command) {
                let label = row.label.as_deref().unwrap_or("");
                let label = if label.is_empty() {
                    intern(humanize_tool_name(bare))
                } else {
                    label
                };
                let label = match row_label_head(row, input.as_ref()) {
                    Some(head) => intern(format!("{head} · {label}")),
                    None => label,
                };
                return from_row(row, label, server.map(str::to_owned));
            }
            let icon = if via_mcp {
                "mcp"
            } else {
                catalogue.fallback.icon.as_str()
            };
            fallback(
                intern(humanize_tool_name(bare)),
                tool_icon(icon).id.as_str(),
                server.map(str::to_owned),
            )
        }
        ToolCall::Mcp { server, tool, .. } => {
            let tag = tool_kind_tag(call);
            let label = intern(humanize_tool_name(tool));
            match catalogue
                .tools
                .iter()
                .find(|row| row.kind.as_deref() == Some(tag))
            {
                Some(row) => from_row(row, label, Some(server.clone())),
                None => fallback(label, "mcp", Some(server.clone())),
            }
        }
        typed => {
            let tag = tool_kind_tag(typed);
            match catalogue
                .tools
                .iter()
                .find(|row| row.kind.as_deref() == Some(tag))
            {
                Some(row) => from_row(row, row.label.as_deref().unwrap_or(tag), None),
                None => fallback(
                    intern(humanize_tool_name(tag)),
                    catalogue.fallback.icon.as_str(),
                    None,
                ),
            }
        }
    }
}

/// The detail a catalogue row names for an `unknown` call: its `detail`
/// input field when the call carries it as text, else the MCP server its
/// name carried.
pub fn catalogue_detail(call: &crate::ToolCall, display: &ToolDisplay) -> String {
    let crate::ToolCall::Unknown { input, .. } = call else {
        return display.server.clone().unwrap_or_default();
    };
    let field = display
        .tool_row()
        .and_then(|row| kept_text(row, row.detail.as_deref()?, input.as_ref()));
    match field {
        Some(value) => value.to_owned(),
        None => display.server.clone().unwrap_or_default(),
    }
}

/// The text that heads a call's chip label (its row's `labelWith` field, on
/// one line): an unresolved `call_mcp_tool`'s server. `None` when the row
/// has no `labelWith` or the call does not carry it.
pub fn label_head(call: &crate::ToolCall) -> Option<String> {
    let crate::ToolCall::Unknown { input, .. } = call else {
        return None;
    };
    row_label_head(tool_display(call).tool_row()?, input.as_ref())
}

fn row_label_head(row: &ToolRow, input: Option<&serde_json::Value>) -> Option<String> {
    let head = kept_text(row, row.label_with.as_deref()?, input)?;
    Some(super::single_line(head))
}

/// A row's kept field `key` as text, read as the doc keeps it or (a call not
/// yet sanitized) under any input name it is kept from; `None` when absent
/// or blank.
fn kept_text<'a>(
    row: &ToolRow,
    key: &str,
    input: Option<&'a serde_json::Value>,
) -> Option<&'a str> {
    let input = input?;
    let names = row
        .keep
        .iter()
        .find(|spec| spec.field == key)
        .map(|spec| spec.names())
        .unwrap_or_else(|| vec![key]);
    names
        .into_iter()
        .find_map(|name| input.get(name)?.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// One counted summary group: its row and its count.
pub fn group_row(id: &str) -> Option<&'static ToolGroup> {
    tool_catalogue().groups.iter().find(|group| group.id == id)
}

/// The kept field that says a call launched work which runs on after the call
/// returned (a background subagent): `async` in the subagent row's `keep`.
pub const BACKGROUND_FIELD: &str = "async";

/// Whether a call only launched background work: its row keeps
/// [`BACKGROUND_FIELD`] and the call carries it true (read like every kept
/// field: the kept name, then the row's `from` names, first present wins).
/// Its chip reads "Started" once it returns, not done (audit A14a).
pub fn launched_in_background(call: &crate::ToolCall) -> bool {
    let (crate::ToolCall::Unknown {
        input: Some(input), ..
    }
    | crate::ToolCall::Mcp {
        input: Some(input), ..
    }) = call
    else {
        return false;
    };
    let Some(row) = tool_display(call).tool_row() else {
        return false;
    };
    row.keep
        .iter()
        .filter(|spec| spec.field == BACKGROUND_FIELD)
        .any(|spec| {
            std::iter::once(spec.field.as_str())
                .chain(spec.from.iter().map(String::as_str))
                .find_map(|name| input.get(name))
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        })
}

/// A group's count words by its `one`/`many` ("1 subagent", "3 subagents"),
/// so a count shown outside a summary line agrees in number the same way.
pub fn group_count(id: &str, n: usize) -> Option<String> {
    let group = group_row(id)?;
    Some(if n == 1 {
        group.one.clone()
    } else {
        group.many.replace("{n}", &n.to_string())
    })
}

/// A run's summary segments, from per-group counts (any order): in the
/// catalogue's group order, adjacent segments sharing a verb merged ("ran 2
/// commands and 1 script", "read 1 file, memory and 2 sessions").
pub fn group_segments(counts: &HashMap<&str, usize>) -> Vec<String> {
    let mut runs: Vec<(&str, Vec<String>)> = Vec::new();
    for group in &tool_catalogue().groups {
        let Some(&n) = counts.get(group.id.as_str()) else {
            continue;
        };
        if n == 0 {
            continue;
        }
        let words = if n == 1 {
            group.one.clone()
        } else {
            group.many.replace("{n}", &n.to_string())
        };
        match runs.last_mut() {
            Some((verb, list)) if *verb == group.verb => list.push(words),
            _ => runs.push((group.verb.as_str(), vec![words])),
        }
    }
    runs.into_iter()
        .map(|(verb, list)| {
            let joined = match list.split_last() {
                Some((last, rest)) if !rest.is_empty() => {
                    format!("{} and {last}", rest.join(", "))
                }
                _ => list.join(""),
            };
            format!("{verb} {joined}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolCall;

    fn unknown(name: &str) -> ToolCall {
        ToolCall::Unknown {
            name: name.into(),
            input: None,
        }
    }

    #[test]
    fn tool_display_vectors() {
        let catalogue = tool_catalogue();
        let icons: Vec<&str> = catalogue.icons.iter().map(|i| i.id.as_str()).collect();
        let groups: Vec<&str> = catalogue.groups.iter().map(|g| g.id.as_str()).collect();
        let mut keys = std::collections::HashSet::new();
        for row in &catalogue.tools {
            assert!(keys.insert(row.key.as_str()), "{}: duplicate key", row.key);
            assert!(
                icons.contains(&row.icon.as_str()),
                "{}: icon {}",
                row.key,
                row.icon
            );
            assert!(
                groups.contains(&row.group.as_str()),
                "{}: group {}",
                row.key,
                row.group
            );
            assert!(
                row.kind.is_some() != !row.names.is_empty(),
                "{}: a kind or names",
                row.key
            );
            let label = row.label.as_deref().unwrap_or_default();
            assert!(!label.contains('_'), "{}: {label}", row.key);
            assert!(
                row.kind.as_deref() == Some("mcp") || !label.is_empty(),
                "{}: a label",
                row.key
            );
            // Each name resolves to this row (memory by its first command).
            for name in &row.names {
                let call = ToolCall::Unknown {
                    name: name.clone(),
                    input: row
                        .commands
                        .first()
                        .map(|c| serde_json::json!({ "command": c })),
                };
                let display = tool_display(&call);
                assert_eq!(display.row, Some(row.key.as_str()), "{name}");
                assert_eq!(display.label, label, "{name}");
                assert_eq!(display.icon, row.icon, "{name}");
                for prefixed in [
                    format!("mcp__cypher__{name}"),
                    format!("mcp_cypher-antigravity_cypher_{name}"),
                    format!("mcp_cypher_{name}"),
                ] {
                    let call = ToolCall::Unknown {
                        name: prefixed.clone(),
                        input: None,
                    };
                    assert_eq!(
                        tool_display(&call).label,
                        tool_display(&unknown(name)).label,
                        "{prefixed}"
                    );
                }
            }
        }
        // A name is in one row unless the rows split it by command.
        let mut seen: HashMap<(&str, &str), &str> = HashMap::new();
        for row in &catalogue.tools {
            for name in &row.names {
                let commands: Vec<&str> = if row.commands.is_empty() {
                    vec![""]
                } else {
                    row.commands.iter().map(String::as_str).collect()
                };
                for command in commands {
                    if let Some(other) = seen.insert((name, command), &row.key) {
                        panic!("{name}/{command}: in {other} and {}", row.key);
                    }
                }
            }
        }
        let mut group_desktops: HashMap<&str, &str> = HashMap::new();
        let mut group_sf_symbols: HashMap<&str, &str> = HashMap::new();
        for group in &catalogue.groups {
            for text in [&group.verb, &group.one, &group.many] {
                assert!(!text.contains('_'), "{}: {text}", group.id);
            }
            assert!(
                icons.contains(&group.icon.as_str()),
                "{}: group icon {}",
                group.id,
                group.icon
            );
            let resolved = tool_icon(&group.icon);
            if let Some(prev) =
                group_desktops.insert(resolved.desktop.as_str(), group.icon.as_str())
            {
                assert_eq!(
                    prev, group.icon,
                    "group icons {prev} and {} share desktop SVG {}",
                    group.icon, resolved.desktop
                );
            }
            if let Some(prev) =
                group_sf_symbols.insert(resolved.sf_symbol.as_str(), group.icon.as_str())
            {
                assert_eq!(
                    prev, group.icon,
                    "group icons {prev} and {} share SF Symbol {}",
                    group.icon, resolved.sf_symbol
                );
            }
        }
        assert!(icons.contains(&catalogue.fallback.icon.as_str()));
        assert!(groups.contains(&catalogue.fallback.group.as_str()));
        for case in &catalogue.fallback.cases {
            let call = unknown(&case.name);
            let display = tool_display(&call);
            assert_eq!(display.label, case.label, "{:?}", case.name);
            assert_eq!(
                catalogue_detail(&call, &display),
                case.detail,
                "{:?}",
                case.name
            );
            assert_eq!(display.icon, case.icon, "{:?}", case.name);
        }
    }

    /// Many synthetic names: the label is never empty, never has `_`, never
    /// two spaces, and starts upper-case when it starts with a letter.
    #[test]
    fn humanised_names_never_show_underscores() {
        let alphabet: Vec<char> = "ab_C-.D1:/ _xYzÜé".chars().collect();
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for prefix in [
            "",
            "mcp__",
            "mcp__srv__",
            "mcp_",
            "mcp_cypher-antigravity_cypher_",
            "mcp_cypher_",
            "mcp__cypher__",
        ] {
            for _ in 0..2000 {
                let len = (next() % 24) as usize;
                let name: String = std::iter::once(prefix.to_owned())
                    .chain(
                        (0..len).map(|_| alphabet[(next() as usize) % alphabet.len()].to_string()),
                    )
                    .collect();
                for call in [
                    unknown(&name),
                    ToolCall::Mcp {
                        server: "srv".into(),
                        tool: name.clone(),
                        input: None,
                    },
                ] {
                    let label = tool_display(&call).label;
                    assert!(!label.is_empty(), "{name:?}");
                    assert!(!label.contains('_'), "{name:?} -> {label:?}");
                    assert!(!label.contains("  "), "{name:?} -> {label:?}");
                    assert_eq!(label.trim(), label, "{name:?}");
                    if let Some(first) = label.chars().next()
                        && first.is_alphabetic()
                    {
                        assert!(!first.is_lowercase(), "{name:?} -> {label:?}");
                    }
                }
            }
        }
    }

    /// iOS `ToolCatalogueTests.testSummariesUseTheCataloguesNouns` reads the
    /// same calls the same way.
    #[test]
    fn summaries_use_the_catalogues_nouns() {
        let edit = || ToolCall::EditFile {
            path: "a.rs".into(),
            old_string: None,
            new_string: None,
        };
        let calls = [
            ToolCall::Exec {
                command: "ls".into(),
            },
            unknown("codemode"),
            edit(),
            edit(),
            ToolCall::ReadFile {
                path: "b.rs".into(),
            },
            unknown("memory"),
            unknown("subagent"),
            unknown("generate_image"),
            unknown("update_focus"),
            unknown("some_new_tool"),
        ];
        let pairs: Vec<(ToolCall, bool)> = calls.into_iter().map(|c| (c, false)).collect();
        assert_eq!(
            super::super::tool_group_summary(&pairs),
            "Ran 1 command, 1 script and 1 subagent · edited 1 file · read 1 file and memory \
             · generated 1 image · called 2 tools"
        );
        let mcp = ToolCall::Mcp {
            server: "github".into(),
            tool: "create_issue".into(),
            input: None,
        };
        assert_eq!(
            super::super::tool_chip_content(&mcp),
            ("Create issue", "github".to_string())
        );
        assert_eq!(tool_icon(tool_display(&mcp).icon).sf_symbol, "server.rack");
    }

    #[test]
    fn group_segments_share_a_verb() {
        let counts: HashMap<&str, usize> = [
            ("command", 2),
            ("script", 1),
            ("read", 1),
            ("read-memory", 1),
            ("session", 2),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            group_segments(&counts),
            vec![
                "ran 2 commands and 1 script",
                "read 1 file, memory and 2 sessions"
            ]
        );
    }
}
