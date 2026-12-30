//! Every field of every registry row struct is classified in
//! `cypher_e2e::fields::SEALED_FIELDS`, sealed or plain, and every type a
//! plain field holds has its text-capable fields classified below (§6.1). A
//! new field — or a new string inside a plain field's type — fails here
//! until someone decides whether it is the owner's or an agent's text
//! (sealed) or metadata (plain).
//!
//! The row structs are read from source (`crates/proto/src`,
//! `crates/doc/src/registry/rows.rs`), so the crate needs no dependency on
//! them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cypher_e2e::fields::{SEALED_FIELDS, rule};
use quote::ToTokens;

/// Each row kind and the struct its rows decode as.
const ROWS: &[(&str, &str)] = &[
    ("devices", "RawDevice"),
    ("spaces", "RawSpace"),
    ("chats", "RawChat"),
    ("sessions", "RawSession"),
    ("bots", "RawBot"),
    ("botWork", "BotWork"),
    ("botNotes", "BotNote"),
    ("botRoutines", "BotRoutine"),
    ("botActivity", "BotActivity"),
    ("botApprovals", "BotApproval"),
    ("botConnections", "BotConnection"),
    ("botInvites", "BotInvite"),
    ("botExchanges", "BotExchange"),
    ("botShortcuts", "BotShortcut"),
    ("botSegments", "BotSegment"),
    ("botDecisions", "BotDecision"),
    ("memoryStores", "MemoryStore"),
    ("customCommands", "CustomCommand"),
];

/// Plain fields the raw decoders keep as untyped JSON, and the type that
/// JSON holds.
const UNTYPED: &[(&str, &str, &str)] = &[
    ("chats", "config", "ChatConfig"),
    // This crate's own `RowE2e` (key ids and wraps, §3.4); the chat list
    // reads only its `state`.
    ("chats", "e2e", "RowE2e"),
    ("sessions", "contextUsage", "ContextUsage"),
    ("sessions", "throughput", "Throughput"),
    ("bots", "scope", "BotScope"),
    ("bots", "capabilities", "BotCapabilities"),
    ("bots", "plans", "PlanSettings"),
    ("bots", "sessionChoice", "SessionChoice"),
    ("bots", "topics", "TopicSettings"),
];

/// Text-capable fields of types inside plain fields, all metadata: ids,
/// names of models, agents and harnesses, paths, versions, times written as
/// text, and the peer's own names (another user's workspace, not this
/// account's text).
const PLAIN_NESTED: &[(&str, &[&str])] = &[
    ("ChatConfig", &["model", "modelOptions"]),
    ("ChatComputerUseConfig", &["model"]),
    ("BotChat", &["botId"]),
    ("BotThread", &["workId", "routineId", "connectionId"]),
    // `topic`: the id of the topic a close pass summarizes.
    ("MemoryChat", &["storeId", "passId", "topic"]),
    ("MemoryScope", &["spaceId", "botId", "agent"]),
    ("ChatStartedBy", &["botId", "workId"]),
    ("ProjectGrant", &["spaceIds"]),
    ("BotScope", &["includeSessions", "excludeSessions"]),
    ("SessionChoice", &["model"]),
    ("RoutineTarget", &["spaceId", "model"]),
    // `time` "HH:MM", `at` an RFC 3339 time.
    ("Schedule", &["time", "at"]),
    (
        "PeerBot",
        &["roomId", "name", "ownerName", "ownerAvatarUrl"],
    ),
    // First and last entry id of a legacy doc's range.
    ("SegmentRange", &["from", "to"]),
    ("TopicPass", &["chatId"]),
    // A Loro version.
    ("SegmentSeal", &["version"]),
    // "YYYY-MM".
    ("MonthUsage", &["month"]),
    // `Project(spaceId)`.
    ("CommandScope", &["project"]),
];

#[derive(Debug, Default)]
struct Def {
    /// `(wire name, identifiers in its type)`.
    fields: Vec<(String, Vec<String>)>,
}

fn camel(name: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in name.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

fn wire_name(field: &syn::Field) -> String {
    for attr in &field.attrs {
        if !attr.path().is_ident("serde") {
            continue;
        }
        let tokens = attr.meta.to_token_stream().to_string();
        if let Some(rest) = tokens.split("rename = \"").nth(1) {
            return rest.split('"').next().unwrap().to_string();
        }
    }
    camel(&field.ident.as_ref().unwrap().to_string())
}

fn idents(ty: &syn::Type) -> Vec<String> {
    ty.to_token_stream()
        .to_string()
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// A struct's or variant's fields; a tuple variant's are named after it.
fn named(fields: &syn::Fields, tuple_name: &str, out: &mut Def) {
    match fields {
        syn::Fields::Named(named) => {
            for field in &named.named {
                out.fields.push((wire_name(field), idents(&field.ty)));
            }
        }
        syn::Fields::Unnamed(unnamed) => {
            for field in &unnamed.unnamed {
                out.fields.push((tuple_name.to_string(), idents(&field.ty)));
            }
        }
        syn::Fields::Unit => {}
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn definitions() -> BTreeMap<String, Def> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = vec![root.join("doc/src/registry/rows.rs")];
    rust_files(&root.join("proto/src"), &mut files);
    let mut defs: BTreeMap<String, Def> = BTreeMap::new();
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        let parsed = syn::parse_file(&source).unwrap_or_else(|e| panic!("{file:?}: {e}"));
        let mut items: Vec<syn::Item> = parsed.items;
        while let Some(item) = items.pop() {
            match item {
                syn::Item::Struct(item) => {
                    named(
                        &item.fields,
                        "",
                        defs.entry(item.ident.to_string()).or_default(),
                    );
                }
                syn::Item::Enum(item) => {
                    let def = defs.entry(item.ident.to_string()).or_default();
                    for variant in &item.variants {
                        let name = variant.ident.to_string();
                        let name = name[..1].to_lowercase() + &name[1..];
                        named(&variant.fields, &name, def);
                    }
                }
                syn::Item::Mod(module) => {
                    if let Some((_, nested)) = module.content {
                        items.extend(nested);
                    }
                }
                _ => {}
            }
        }
    }
    defs
}

fn text_capable(idents: &[String]) -> bool {
    idents
        .iter()
        .any(|ident| matches!(ident.as_str(), "String" | "str" | "Value" | "Map"))
}

/// Walk the types a plain field holds; every text-capable field of each
/// must be listed in [`PLAIN_NESTED`].
fn walk(
    defs: &BTreeMap<String, Def>,
    types: Vec<String>,
    path: &str,
    seen: &mut BTreeSet<String>,
    problems: &mut Vec<String>,
) {
    for ty in types {
        if !defs.contains_key(&ty) || !seen.insert(ty.clone()) {
            continue;
        }
        let allowed: &[&str] = PLAIN_NESTED
            .iter()
            .find(|(name, _)| *name == ty)
            .map_or(&[], |(_, fields)| fields);
        for (field, idents) in &defs[&ty].fields {
            if text_capable(idents) && !allowed.contains(&field.as_str()) {
                problems.push(format!(
                    "{path} → {ty}.{field}: text inside a plain field; classify it in PLAIN_NESTED or seal the field"
                ));
            }
            walk(
                defs,
                idents.clone(),
                &format!("{path} → {ty}"),
                seen,
                problems,
            );
        }
    }
}

#[test]
fn every_row_field_is_classified() {
    let defs = definitions();
    let mut problems = Vec::new();
    let table: BTreeSet<&str> = SEALED_FIELDS.iter().map(|r| r.kind).collect();
    let rows: BTreeSet<&str> = ROWS.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(table, rows, "SEALED_FIELDS and ROWS list the same kinds");
    let mut seen = BTreeSet::new();
    for (kind, name) in ROWS {
        let rule = rule(kind).unwrap();
        let def = defs
            .get(*name)
            .unwrap_or_else(|| panic!("{kind}: no struct {name}"));
        let wire: BTreeSet<&str> = def.fields.iter().map(|(f, _)| f.as_str()).collect();
        for sealed in rule.sealed {
            if !wire.contains(sealed.field) {
                problems.push(format!(
                    "{kind}.{}: sealed but {name} has no such field",
                    sealed.field
                ));
            }
        }
        for (field, idents) in &def.fields {
            let sealed = rule.sealed_field(field).is_some();
            if !sealed && !rule.plain.contains(&field.as_str()) {
                problems.push(format!("{kind}.{field} ({name}) is not classified"));
                continue;
            }
            if sealed {
                continue;
            }
            let mut types = idents.clone();
            if idents.iter().any(|i| i == "Value") {
                match UNTYPED.iter().find(|(k, f, _)| k == kind && f == field) {
                    Some((_, _, ty)) => types.push(ty.to_string()),
                    None => problems.push(format!(
                        "{kind}.{field}: plain untyped JSON; name its type in UNTYPED"
                    )),
                }
            }
            walk(
                &defs,
                types,
                &format!("{kind}.{field}"),
                &mut seen,
                &mut problems,
            );
        }
    }
    assert!(problems.is_empty(), "\n{}\n", problems.join("\n"));
}

/// Every registry kind constant names a classified kind.
#[test]
fn every_registry_kind_is_in_the_table() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = vec![root.join("doc/src/registry.rs")];
    rust_files(&root.join("proto/src"), &mut files);
    let mut kinds = BTreeSet::new();
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        for line in source.lines() {
            let line = line.trim_start();
            let line = line
                .strip_prefix("pub(crate) ")
                .or(line.strip_prefix("pub "))
                .unwrap_or(line);
            if let Some(rest) = line.strip_prefix("const KIND_")
                && let Some(value) = rest.split("&str = \"").nth(1)
            {
                kinds.insert(value.split('"').next().unwrap().to_string());
            }
        }
    }
    assert!(kinds.len() >= 17, "{kinds:?}");
    for kind in kinds {
        assert!(
            rule(&kind).is_some(),
            "registry kind {kind} is not in SEALED_FIELDS"
        );
    }
}
