//! Antigravity terms (docs/design/antigravity.md §0): Cypher drives the
//! owner's own `agy` and never touches its sign-in. No Cypher code may name
//! agy's token files, its keyring entries, or any `~/.gemini` path except
//! the plugin folder where the Cypher plugin is installed
//! (`~/.gemini/config/plugins`, whose own `plugin.json` the driver reads).
//!
//! This walks every source file of the tree (Rust, TypeScript/JavaScript,
//! Swift, shell, Python and JSON, skipping build output and dependencies)
//! and fails on any such name. Recorded agy frames in
//! `protocol/vectors/agy-acp-v1.json` carry agy's own artifact paths
//! (`~/.gemini/antigravity-cli/brain/…`) as data; JSON is held only to the
//! credential names, never to the folder rule.

use std::path::{Path, PathBuf};

/// Names of credential stores; built from parts so this file never names
/// them itself.
fn credential_names() -> Vec<String> {
    [
        ["oauth", "_creds"],
        ["google", "_accounts"],
        ["antigravity-", "oauth"],
        ["mcp-oauth", "-tokens"],
        ["gemini-", "credentials"],
        ["antigravity-", "credentials"],
    ]
    .iter()
    .map(|parts| parts.concat())
    .collect()
}

/// Ways to read a keyring or keychain entry.
const KEYRING_READS: [&str; 4] = [
    "find-generic-password",
    "keytar",
    "napi-rs/keyring",
    "SecItemCopyMatching",
];

const CODE: [&str; 9] = ["rs", "ts", "mts", "mjs", "js", "cjs", "swift", "sh", "py"];

const SKIP_DIRS: [&str; 9] = [
    "target",
    "node_modules",
    ".git",
    ".build",
    "DerivedData",
    "dist",
    "build",
    ".wrangler",
    "Pods",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) {
                walk(&path, out);
            }
        } else if kind.is_file() {
            out.push(path);
        }
    }
}

/// A line's `.gemini` mentions that are not the plugin folder.
fn names_a_gemini_path_beyond_plugins(line: &str) -> bool {
    let mut rest = line;
    while let Some(at) = rest.find(".gemini") {
        let after = &rest[at + ".gemini".len()..];
        // `.gemini/config/plugins` or `".gemini", "config", "plugins"`.
        let tail: String = after
            .chars()
            .filter(|c| !matches!(c, '"' | '\'' | '`' | ',' | ' ' | '/' | '\\'))
            .take("configplugins".len())
            .collect();
        if tail != "configplugins" {
            return true;
        }
        rest = after;
    }
    false
}

fn offences(path: &Path, text: &str, names: &[String]) -> Vec<String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let code = CODE.contains(&ext);
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let lower = line.to_lowercase();
        let mut why = None;
        if let Some(name) = names.iter().find(|name| lower.contains(name.as_str())) {
            why = Some(format!("names `{name}`"));
        } else if code && names_a_gemini_path_beyond_plugins(line) {
            why = Some("names a ~/.gemini path other than config/plugins".to_owned());
        } else if (lower.contains("antigravity")
            || lower.contains("gemini")
            || lower.contains("agy"))
            && let Some(read) = KEYRING_READS
                .iter()
                .find(|read| lower.contains(&read.to_lowercase()))
        {
            why = Some(format!("reads a keyring (`{read}`) next to agy"));
        }
        if let Some(why) = why {
            out.push(format!(
                "{}:{}: {why}: {}",
                path.display(),
                n + 1,
                line.trim()
            ));
        }
    }
    out
}

#[test]
fn no_cypher_code_names_agys_credentials() {
    let root = repo_root();
    let names = credential_names();
    let this = Path::new(file!())
        .file_name()
        .expect("this file")
        .to_owned();
    let mut files = Vec::new();
    for top in ["crates", "pi-runtime", "apps", "scripts", "protocol"] {
        walk(&root.join(top), &mut files);
    }
    assert!(
        files.len() > 500,
        "the walk found only {} files under {}",
        files.len(),
        root.display()
    );
    let mut found = Vec::new();
    let mut scanned = 0;
    for path in files {
        if path.file_name() == Some(this.as_os_str()) {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !(CODE.contains(&ext) || ext == "json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        scanned += 1;
        found.extend(offences(&path, &text, &names));
    }
    assert!(scanned > 300, "scanned only {scanned} source files");
    assert!(
        found.is_empty(),
        "Cypher code must never name agy's credentials:\n{}",
        found.join("\n")
    );
}

/// The rule itself: what it lets through and what it catches.
#[test]
fn the_rule_catches_credential_names_and_lets_the_plugin_folder_through() {
    let names = credential_names();
    let rs = Path::new("x.rs");
    let ok = [
        r#"home.join(".gemini/config/plugins").join(PLUGIN_NAME)"#,
        r#"join(homedir(), ".gemini", "config", "plugins")"#,
        "security find-generic-password -s svc -w",
        "let tokens = usage.input_tokens;",
    ];
    for line in ok {
        assert!(offences(rs, line, &names).is_empty(), "{line}");
    }
    let bad = [
        format!(r#"home.join(".gemini/{}.json")"#, names[0]),
        r#"join(homedir(), ".gemini", "antigravity-cli")"#.to_owned(),
        r#"read("~/.gemini/settings.json")"#.to_owned(),
        "security find-generic-password -s antigravity -w".to_owned(),
        format!("let f = \"{}\";", names[2]),
    ];
    for line in &bad {
        assert!(!offences(rs, line, &names).is_empty(), "{line}");
    }
    // Recorded frames (JSON) may carry agy's artifact paths as data.
    let json = Path::new("v.json");
    assert!(
        offences(
            json,
            r#""path": "/Users/o/.gemini/antigravity-cli/brain/x""#,
            &names
        )
        .is_empty()
    );
    assert!(!offences(json, &format!(r#""f": "{}""#, names[1]), &names).is_empty());
}
