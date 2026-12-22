//! Device-scoped settings for the Runtime's permission extension
//! (`pi-runtime/extensions/cypher-permissions.ts`, design in
//! `docs/design/permission-control.md`).
//!
//! The extension owns every decision; it reads `permissions.json` from the Pi
//! agent directory at the start of each turn. Its master switch, `enabled`,
//! is on unless the file sets it to `false` ([`control_enabled`]), and is read
//! when Pi starts: while off the extension registers nothing. The engine edits
//! the part of
//! that file Settings → Permissions shows and leaves everything else as the
//! user wrote it (levels, `remove` lists, unknown fields). It also reports
//! whether this device can sandbox at all: the extension stands down where
//! Landstrip's `doctor` fails.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::pi::runtime::PiRuntimePaths;
use crate::pi::sandbox_host::{SandboxProblem, read_host_facts, sandbox_problem};

const FILE_NAME: &str = "permissions.json";
const EXTENSION: &str = "extensions/cypher-permissions.ts";
const MAX_PATTERNS: usize = 256;
const MAX_PATTERN_CHARS: usize = 512;
const MAX_COMMAND_WORDS: usize = 32;
/// Programs a command rule cannot start with: each can run any other
/// command, or (the builtins) change the variables and lookups of the
/// commands after it. Kept in step with `pi-runtime/policy/commands.ts`.
const BANNED_PROGRAMS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "csh",
    "tcsh",
    "fish",
    "nu",
    "pwsh",
    "powershell",
    "env",
    "sudo",
    "doas",
    "su",
    "xargs",
    "eval",
    "exec",
    "command",
    "builtin",
    "nohup",
    "time",
    "timeout",
    "nice",
    "watch",
    "script",
    "parallel",
    "caffeinate",
    "python",
    "python2",
    "python3",
    "node",
    "deno",
    "bun",
    "bunx",
    "npx",
    "pnpx",
    "uvx",
    "pipx",
    "ruby",
    "perl",
    "php",
    "lua",
    "tclsh",
    "Rscript",
    "osascript",
    "expect",
    "awk",
    "gawk",
    "sed",
    "find",
    "source",
    ".",
    "trap",
    "export",
    "declare",
    "typeset",
    "readonly",
    "local",
    "unset",
    "set",
    "shopt",
    "enable",
    "hash",
    "alias",
    "read",
    "mapfile",
    "readarray",
    "let",
    "getopts",
];
/// Builtins that never need to leave the sandbox.
const INERT_PROGRAMS: &[&str] = &[
    "cd", "pushd", "popd", "pwd", "true", "false", ":", "echo", "printf", "sleep", "test", "[",
    "exit", "return", "break", "continue", "wait", "shift",
];

/// Cypher's built-in sensitive path patterns (credentials, private keys,
/// secrets, browser stores, Cypher/Pi auth and transcripts). Kept in exact
/// step with `DEFAULT_SENSITIVE` in `pi-runtime/policy/config.ts` (enforced by
/// `default_sensitive_patterns_match_runtime_config`).
pub const DEFAULT_SENSITIVE: &[&str] = &[
    // Credentials in the home directory. In ~/.ssh the config, the known hosts
    // and the public keys are not secret.
    "~/.ssh/**",
    "!~/.ssh/config",
    "!~/.ssh/known_hosts",
    "!~/.ssh/known_hosts.old",
    "!~/.ssh/*.pub",
    "~/.gnupg/**",
    "~/.aws/**",
    "~/.azure/**",
    "~/.config/gcloud/**",
    "~/.kube/**",
    "~/.docker/config.json",
    "~/.netrc",
    "~/.npmrc",
    "~/.pypirc",
    "~/.config/gh/**",
    "~/.git-credentials",
    "~/.config/git/credentials",
    "~/.config/sops/age/keys.txt",
    "~/.android/adbkey",
    "~/.gem/credentials",
    "~/.m2/settings.xml",
    "~/.m2/settings-security.xml",
    "~/.config/glab-cli/config.yml",
    "~/.config/configstore/*.json",
    "~/.ngrok2/ngrok.yml",
    "~/.config/ngrok/ngrok.yml",
    "~/.cargo/credentials",
    "~/.cargo/credentials.toml",
    "~/.vault-token",
    "~/.config/hub",
    "~/.terraform.d/credentials.tfrc.json",
    "~/.pgpass",
    "~/.my.cnf",
    "~/.s3cfg",
    "~/.config/rclone/rclone.conf",
    "~/.cache/huggingface/token",
    "~/.huggingface/token",
    "~/.claude/.credentials.json",
    "~/.codex/auth.json",
    "~/.config/op/**",
    "~/.password-store/**",
    "~/.local/share/keyrings/**",
    "~/Library/Keychains/**",
    "~/Library/Cookies/**",
    "~/Library/Application Support/Google/Chrome/**",
    "~/Library/Application Support/BraveSoftware/**",
    "~/Library/Application Support/Microsoft Edge/**",
    "~/Library/Application Support/Arc/**",
    "~/Library/Application Support/Firefox/**",
    "~/Library/Safari/**",
    "~/.mozilla/**",
    "~/.config/google-chrome/**",
    "~/.config/chromium/**",
    // A process's environment, as a file (Linux).
    "/proc/*/environ",
    "/proc/self/environ",
    // Secrets in any project.
    "**/.env",
    "**/.env.*",
    "!**/.env.example",
    "!**/.env.sample",
    "!**/.env.template",
    "**/*.pem",
    "**/*.key",
    "**/id_rsa*",
    "**/id_ed25519*",
    "**/id_ecdsa*",
    "**/*.p12",
    "**/*.pfx",
    "**/*.keystore",
    "**/*.jks",
    "**/.envrc",
    "**/*.env",
    "!**/*.example.env",
    "!**/*.sample.env",
    "**/*.p8",
    "**/.dev.vars",
    "**/service-account*.json",
    "**/*-service-account.json",
    // Cypher's and Pi's own credentials and other chats' transcripts. Not the
    // files the user attached to a chat (`uploads/`): they are there to be read.
    "~/.cypher*/session.json",
    "~/.cypher*/*/session.json",
    "~/.cypher*/github-account.json",
    "~/.cypher*/*/github-account.json",
    "~/.cypher*/profiles/**",
    "~/.cypher*/*/profiles/**",
    "~/.cypher*/orgs/**",
    "~/.cypher*/*/orgs/**",
    "!~/.cypher*/orgs/*/*/uploads/**",
    "!~/.cypher*/*/orgs/*/*/uploads/**",
    "!~/.cypher*/profiles/*/uploads/**",
    "!~/.cypher*/*/profiles/*/uploads/**",
    "~/.cypher*/pi-runtime/agent/auth.json",
    "~/.cypher*/*/pi-runtime/agent/auth.json",
    "~/.cypher*/pi-runtime/agent/mcp-auth.json",
    "~/.cypher*/*/pi-runtime/agent/mcp-auth.json",
    "~/.cypher*/pi-runtime/agent/sessions/**",
    "~/.cypher*/*/pi-runtime/agent/sessions/**",
    "~/.pi/agent/auth.json",
    "~/.pi/agent/sessions/**",
];

struct CompiledSensitivePattern {
    source: &'static str,
    regex: Regex,
    exception: bool,
}

/// Convert a glob fragment (matching `pi-runtime/policy/glob.ts` `globToRegExp`)
/// into regex source without anchors. `leading_slash` notes whether the
/// preceding character is `/` (so leading `**/` or `/**` behaves identically).
fn push_glob_regex(out: &mut String, pattern: &str) {
    let bytes = pattern.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = pattern[i..].chars().next().expect("valid utf-8 boundary");
        let len = ch.len_utf8();
        if ch == '*' {
            if pattern[i + 1..].starts_with('*') {
                let at_start = i == 0 || bytes[i - 1] == b'/';
                let slash_after = pattern[i + 2..].starts_with('/');
                if at_start && slash_after {
                    // `**/` matches zero or more whole directories.
                    out.push_str("(?:.*/)?");
                    i += 3;
                    continue;
                }
                if at_start && i + 2 == bytes.len() {
                    // A trailing `/**` also matches the directory itself.
                    if out.ends_with('/') {
                        out.pop();
                        out.push_str("(?:/.*)?");
                    } else {
                        out.push_str(".*");
                    }
                    i += 2;
                    continue;
                }
                out.push_str(".*");
                i += 2;
                continue;
            }
            out.push_str("[^/]*");
            i += 1;
            continue;
        }
        if ch == '?' {
            out.push_str("[^/]");
            i += 1;
            continue;
        }
        if ch == '['
            && i + 2 <= bytes.len()
            && let Some(rel_end) = pattern[i + 2..].find(']')
        {
            let end = i + 2 + rel_end;
            let body = &pattern[i + 1..end];
            out.push('[');
            let body = if let Some(rest) = body.strip_prefix('!') {
                out.push('^');
                rest
            } else {
                body
            };
            for c in body.chars() {
                if c == '\\' {
                    out.push_str("\\\\");
                } else {
                    out.push(c);
                }
            }
            out.push(']');
            i = end + 1;
            continue;
        }
        if matches!(
            ch,
            '\\' | '^' | '$' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        ) {
            out.push('\\');
        }
        out.push(ch);
        i += len;
    }
}

fn compile_sensitive_pattern(
    pattern: &'static str,
    home: &str,
    case_insensitive: bool,
) -> CompiledSensitivePattern {
    let (exception, body) = match pattern.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, pattern),
    };
    let mut source = String::with_capacity(pattern.len() * 2 + home.len() + 16);
    if case_insensitive {
        source.push_str("(?i)");
    }
    source.push('^');
    let home_trimmed = home.trim_end_matches('/');
    if let Some(rest) = body.strip_prefix("~/") {
        // Escape `home` literally so unusual characters in `$HOME` never act as
        // glob wildcards, while compiling the pattern tail as a glob.
        source.push_str(&regex::escape(home_trimmed));
        let mut tail = String::with_capacity(rest.len() + 1);
        tail.push('/');
        tail.push_str(rest);
        push_glob_regex(&mut source, &tail);
    } else if body == "~" {
        if home_trimmed.is_empty() {
            source.push('/');
        } else {
            source.push_str(&regex::escape(home_trimmed));
        }
    } else if body.starts_with('/') {
        push_glob_regex(&mut source, body);
    } else if body.starts_with("**/") {
        let anchored = format!("/{body}");
        push_glob_regex(&mut source, &anchored);
    } else {
        let anchored = format!("/**/{body}");
        push_glob_regex(&mut source, &anchored);
    }
    source.push('$');
    CompiledSensitivePattern {
        source: pattern,
        regex: Regex::new(&source).expect("built-in sensitive pattern compiles"),
        exception,
    }
}

type CompiledSensitiveList = Arc<Vec<CompiledSensitivePattern>>;
type SensitivePatternCache = Mutex<Option<(String, CompiledSensitiveList)>>;

fn compiled_default_sensitive(home: &str) -> CompiledSensitiveList {
    static CACHE: OnceLock<SensitivePatternCache> = OnceLock::new();
    let case_insensitive = cfg!(target_os = "macos");
    let slot = CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((cached_home, compiled)) = guard.as_ref()
        && cached_home == home
    {
        return compiled.clone();
    }
    let compiled: CompiledSensitiveList = Arc::new(
        DEFAULT_SENSITIVE
            .iter()
            .map(|&pattern| compile_sensitive_pattern(pattern, home, case_insensitive))
            .collect(),
    );
    *guard = Some((home.to_owned(), compiled.clone()));
    compiled
}

fn normalize_path_str(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() && raw.starts_with('/') {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn path_is_under_components(path: &Path, root: &Path) -> bool {
    let mut path_it = path.components();
    for root_comp in root.components() {
        let Some(path_comp) = path_it.next() else {
            return false;
        };
        let same = if cfg!(target_os = "macos") {
            path_comp
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&root_comp.as_os_str().to_string_lossy())
        } else {
            path_comp == root_comp
        };
        if !same {
            return false;
        }
    }
    true
}

/// First built-in sensitive pattern (`DEFAULT_SENSITIVE`) that matches `path`
/// under `home`, respecting `!` exceptions — matching `pi-runtime/policy/paths.ts`
/// (`matchPatterns` / `PathContext::classify`).
///
/// When `own_dir` is supplied and `path` lies inside it, positive patterns that
/// cover `own_dir` itself (such as `~/.cypher*/orgs/**` covering a workspace's
/// own folder) are skipped while file-level secret patterns (`.env`, keys, …)
/// still apply.
pub fn matching_sensitive_pattern(
    path: &Path,
    home: &Path,
    own_dir: Option<&Path>,
) -> Option<&'static str> {
    let path_str = normalize_path_str(path);
    let home_str = normalize_path_str(home);
    let compiled = compiled_default_sensitive(&home_str);
    let own_str = own_dir
        .filter(|own| path_is_under_components(path, own))
        .map(normalize_path_str);
    let mut hit: Option<&'static str> = None;
    for pattern in compiled.iter() {
        if let Some(own) = own_str.as_deref()
            && !pattern.exception
            && pattern.regex.is_match(own)
        {
            continue;
        }
        if !pattern.regex.is_match(&path_str) {
            continue;
        }
        if pattern.exception {
            return None;
        }
        hit.get_or_insert(pattern.source);
    }
    hit
}

/// Check `path` against Cypher's built-in sensitive path rules using this host's
/// home directory (checking both the canonicalized and raw `$HOME` so symlinked
/// home roots such as macOS `/var` -> `/private/var` match reliably).
pub fn matching_host_sensitive_pattern(
    path: &Path,
    own_dir: Option<&Path>,
) -> Option<&'static str> {
    let raw_home = cypher_env::home_dir();
    let canon_home = std::fs::canonicalize(&raw_home).unwrap_or_else(|_| raw_home.clone());
    matching_sensitive_pattern(path, &canon_home, own_dir).or_else(|| {
        (canon_home != raw_home)
            .then(|| matching_sensitive_pattern(path, &raw_home, own_dir))
            .flatten()
    })
}

/// Whether `path` matches Cypher's built-in sensitive path rules on this host.
pub fn is_sensitive_path(path: &Path) -> bool {
    matching_host_sensitive_pattern(path, None).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalMode {
    /// Rejected at once.
    Deny,
    /// A human decides.
    Ask,
    /// The judge model may approve once; anything else goes to a human.
    Assisted,
}

/// How sandboxed commands reach the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkMode {
    /// Directly (off only while a command can read a secret).
    Open,
    /// Only through a proxy that lets allowed domains through and asks for
    /// the rest.
    Filtered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolDecision {
    Allow,
    Elevate,
    Deny,
}

/// Approval modes for the elevations the defaults produce. Sensitive
/// requests can never be `assisted` (the extension enforces the same rule).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionApprovals {
    pub external_write: ApprovalMode,
    pub protected_write: ApprovalMode,
    pub sensitive_read: ApprovalMode,
    pub sensitive_write: ApprovalMode,
    /// A domain outside the filter's allowlist, or direct network for one
    /// command.
    pub network: ApprovalMode,
    pub tools: ApprovalMode,
    /// Running a command outside the sandbox.
    #[serde(default = "assisted")]
    pub escalate: ApprovalMode,
}

fn assisted() -> ApprovalMode {
    ApprovalMode::Assisted
}

/// Model first for every kind, as the extension's `DEFAULT_APPROVAL` (round 3,
/// 2026-11-23): the judge decides and asks the user only with a concrete
/// concern. A write to a protected file (it runs code later) is a danger the
/// judge approves once, never for the chat; the permission system's own files
/// have no setting: always the user (the extension's floor).
impl Default for PermissionApprovals {
    fn default() -> Self {
        Self {
            external_write: ApprovalMode::Assisted,
            protected_write: ApprovalMode::Assisted,
            sensitive_read: ApprovalMode::Assisted,
            sensitive_write: ApprovalMode::Assisted,
            network: ApprovalMode::Assisted,
            tools: ApprovalMode::Assisted,
            escalate: ApprovalMode::Assisted,
        }
    }
}

const APPROVAL_KEYS: [&str; 7] = [
    "external.write",
    "protected.write",
    "sensitive.read",
    "sensitive.write",
    "network",
    "tools",
    "escalate",
];

impl PermissionApprovals {
    fn get(&self, key: &str) -> ApprovalMode {
        match key {
            "external.write" => self.external_write,
            "protected.write" => self.protected_write,
            "sensitive.read" => self.sensitive_read,
            "sensitive.write" => self.sensitive_write,
            "network" => self.network,
            "escalate" => self.escalate,
            _ => self.tools,
        }
    }

    fn set(&mut self, key: &str, mode: ApprovalMode) {
        match key {
            "external.write" => self.external_write = mode,
            "protected.write" => self.protected_write = mode,
            "sensitive.read" => self.sensitive_read = mode,
            "sensitive.write" => self.sensitive_write = mode,
            "network" => self.network = mode,
            "escalate" => self.escalate = mode,
            _ => self.tools = mode,
        }
    }
}

/// An "always allow" rule a human approval wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRule {
    pub capability: String,
    /// An absolute path (its subtree), or `tool:<name>`.
    pub path: String,
    #[serde(default)]
    pub created_at: String,
    /// The project it applies in (the repository, else the working
    /// directory); every project when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CommandDecision {
    /// Runs outside the sandbox without asking.
    Allow,
    /// Always asks before leaving the sandbox.
    Ask,
    /// Never runs.
    Deny,
}

/// A command rule: matching commands run outside the sandbox, ask first, or
/// never run (`pi-runtime/policy/commands.ts`). `Always allow` on an
/// escalation writes one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandRule {
    /// The program, then words: `*` globs within a word, `**` is any words.
    #[serde(rename = "match")]
    pub pattern: Vec<String>,
    pub decision: CommandDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The program's contents, for a program in a writable place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub created_at: String,
    /// The project it applies in ("Always in <project>"); every project when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Variables an `allow` may see assigned in front of the command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// The user acknowledged that it may vouch for a dangerous command
    /// (`pi-runtime/policy/risk.ts`); no dialog sets it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub acknowledge_danger: bool,
}

impl CommandRule {
    pub fn validate(&self) -> Result<(), String> {
        let words = &self.pattern;
        if words.is_empty() || words.len() > MAX_COMMAND_WORDS {
            return Err("A command pattern has 1 to 32 words.".into());
        }
        if words.iter().any(|word| {
            word.is_empty()
                || word.chars().count() > MAX_PATTERN_CHARS
                || word.contains(['\r', '\n', '\0'])
        }) {
            return Err("Each command pattern word is a non-empty line of text.".into());
        }
        let program = &words[0];
        if program == "**" || program.contains(['*', '?', '[']) {
            return Err("A command pattern starts with the literal program name.".into());
        }
        let name = program.rsplit('/').next().unwrap_or(program);
        if BANNED_PROGRAMS.contains(&name) || INERT_PROGRAMS.contains(&name) {
            return Err(format!("`{name}` cannot start a command pattern."));
        }
        if self
            .sha256
            .as_ref()
            .is_some_and(|hash| hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("A pinned program hash is 64 hex digits.".into());
        }
        if self
            .label
            .as_ref()
            .is_some_and(|label| label.chars().count() > 512 || label.contains('\0'))
        {
            return Err("A command rule's label is too long.".into());
        }
        if self.project.as_ref().is_some_and(|project| {
            !project.starts_with('/') || project.contains(['\r', '\n', '\0'])
        }) {
            return Err("A command rule's project is an absolute path.".into());
        }
        if self.env.iter().any(|name| {
            name.is_empty()
                || name.starts_with(|c: char| c.is_ascii_digit())
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }) {
            return Err("A command rule's variables are names like NODE_ENV.".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PiPermissionSettings {
    /// The master switch. On by default ([`control_enabled`]); applies from
    /// the next run.
    pub enabled: bool,
    pub approval: PermissionApprovals,
    /// `provider/model` for the judge; empty uses the chat's own model.
    pub judge_model: String,
    /// The default for MCP and other extension tools.
    pub tools_default: ToolDecision,
    /// Per tool (`mcp__server__tool`) or per MCP server (`mcp:server`).
    pub tool_overrides: BTreeMap<String, ToolDecision>,
    /// Patterns added to the built-in lists (`~/x`, `<root>/x`, `**/x`).
    pub sensitive: Vec<String>,
    pub protected: Vec<String>,
    pub writable_support: Vec<String>,
    /// Dev servers and tests on localhost.
    pub local_binding: bool,
    /// Unix sockets commands may use (`~/.docker/run/docker.sock`).
    pub unix_sockets: Vec<String>,
    pub network_mode: NetworkMode,
    /// Domains added to the filter's built-in allowlist (`*.x` covers
    /// subdomains).
    pub allow_domains: Vec<String>,
    pub rules: Vec<PermissionRule>,
    pub commands: Vec<CommandRule>,
}

impl Default for PiPermissionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            approval: PermissionApprovals::default(),
            judge_model: String::new(),
            tools_default: ToolDecision::Allow,
            tool_overrides: BTreeMap::new(),
            sensitive: Vec::new(),
            protected: Vec::new(),
            writable_support: Vec::new(),
            local_binding: true,
            unix_sockets: Vec::new(),
            network_mode: NetworkMode::Open,
            allow_domains: Vec::new(),
            rules: Vec::new(),
            commands: Vec::new(),
        }
    }
}

/// Whether this device enforces anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiPermissionStatus {
    /// The active Runtime ships the extension.
    pub installed: bool,
    /// Landstrip works here; without it the extension stands down.
    pub sandbox_available: bool,
    /// `seatbelt`, `landlock+seccomp`, …
    pub implementation: Option<String>,
    pub error: Option<String>,
    /// The last review found no working reviewing model (none set up, sign-in or quota, a timeout,
    /// an error): what Settings says, as the Runtime worded it (`reviewer_problem`). Cleared by the
    /// next review that answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// When the sandbox is unavailable: why, read from this host's facts, and
    /// the one command that fixes it when a scoped fix exists
    /// ([`crate::pi::sandbox_host`]). Absent from older engines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<SandboxProblem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiPermissionSnapshot {
    pub settings: PiPermissionSettings,
    pub status: PiPermissionStatus,
    /// `permissions.json` exists but is not valid JSON: saving would replace it.
    pub unreadable: bool,
}

pub fn settings_path(paths: &PiRuntimePaths) -> PathBuf {
    paths.agent_dir.join(FILE_NAME)
}

fn strings(value: Option<&Value>) -> Vec<String> {
    let list = match value {
        Some(Value::Array(items)) => Some(items),
        Some(Value::Object(object)) => object.get("add").and_then(Value::as_array),
        _ => None,
    };
    list.map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
    .unwrap_or_default()
}

/// The master switch over the parsed user file (an empty object when the
/// file is missing or unreadable): on unless `enabled` is the boolean `false`,
/// which only the owner's Settings writes. The Runtime's
/// `permissionControlEnabled` (`pi-runtime/policy/config.ts`) applies the same
/// rule; `protocol/vectors/permission-control-v1.json` pins both. Before
/// December 2026 only `true` turned it on.
pub fn control_enabled(root: &Value) -> bool {
    root.get("enabled") != Some(&Value::Bool(false))
}

/// The master switch on this device, read from the file now.
pub fn control_enabled_on(paths: &PiRuntimePaths) -> bool {
    control_enabled(&Value::Object(read_root(&settings_path(paths)).0))
}

fn decision(value: Option<&Value>) -> Option<ToolDecision> {
    value.and_then(|value| serde_json::from_value(value.clone()).ok())
}

/// The UI's view of a parsed file. Fields the UI does not own are ignored here
/// and preserved by [`save`].
pub fn from_json(root: &Value) -> PiPermissionSettings {
    let mut settings = PiPermissionSettings {
        enabled: control_enabled(root),
        ..PiPermissionSettings::default()
    };
    if let Some(approval) = root.get("approval").and_then(Value::as_object) {
        for key in APPROVAL_KEYS {
            if let Some(mode) = approval
                .get(key)
                .and_then(|value| serde_json::from_value::<ApprovalMode>(value.clone()).ok())
            {
                settings.approval.set(key, mode);
            }
        }
    }
    if let Some(model) = root
        .get("judge")
        .and_then(|judge| judge.get("model"))
        .and_then(Value::as_str)
    {
        settings.judge_model = model.to_owned();
    }
    if let Some(tools) = root.get("tools") {
        if let Some(default) = decision(tools.get("mcp")) {
            settings.tools_default = default;
        }
        if let Some(overrides) = tools.get("overrides").and_then(Value::as_object) {
            settings.tool_overrides = overrides
                .iter()
                .filter_map(|(name, value)| Some((name.clone(), decision(Some(value))?)))
                .collect();
        }
    }
    settings.sensitive = strings(root.get("sensitive"));
    settings.protected = strings(root.get("protected"));
    settings.writable_support = strings(root.get("writableSupport"));
    if let Some(network) = root.get("network") {
        if let Some(binding) = network.get("localBinding").and_then(Value::as_bool) {
            settings.local_binding = binding;
        }
        settings.unix_sockets = strings(network.get("unixSockets"));
        if let Some(mode) = network
            .get("mode")
            .and_then(|value| serde_json::from_value::<NetworkMode>(value.clone()).ok())
        {
            settings.network_mode = mode;
        }
        settings.allow_domains = strings(network.get("allowDomains"));
    }
    if let Some(rules) = root.get("rules").and_then(Value::as_array) {
        settings.rules = rules
            .iter()
            .filter_map(|rule| serde_json::from_value(rule.clone()).ok())
            .collect();
    }
    if let Some(commands) = root.get("commands").and_then(Value::as_array) {
        settings.commands = commands
            .iter()
            .filter_map(|rule| serde_json::from_value::<CommandRule>(rule.clone()).ok())
            .filter(|rule| rule.validate().is_ok())
            .collect();
    }
    settings
}

impl PiPermissionSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.commands.len() > 4096 {
            return Err("Too many command rules.".into());
        }
        for rule in &self.commands {
            rule.validate()?;
        }
        if self.judge_model.chars().count() > 256 || self.judge_model.contains(['\r', '\n', '\0']) {
            return Err("The judge model id is invalid.".into());
        }
        for (label, list) in [
            ("sensitive patterns", &self.sensitive),
            ("protected patterns", &self.protected),
            ("writable paths", &self.writable_support),
            ("Unix sockets", &self.unix_sockets),
            ("allowed domains", &self.allow_domains),
        ] {
            if list.len() > MAX_PATTERNS {
                return Err(format!("Too many {label}."));
            }
            for pattern in list {
                if pattern.trim().is_empty()
                    || pattern.chars().count() > MAX_PATTERN_CHARS
                    || pattern.contains(['\r', '\n', '\0'])
                {
                    return Err(format!("Invalid entry in {label}: {pattern:?}"));
                }
            }
        }
        // An exception widens the built-in sensitive list; that is the
        // `remove` list's job, edited in the file itself.
        if self
            .sensitive
            .iter()
            .any(|pattern| pattern.starts_with('!'))
        {
            return Err("Sensitive patterns cannot start with \"!\".".into());
        }
        if self.allow_domains.iter().any(|domain| {
            let name = domain.strip_prefix("*.").unwrap_or(domain);
            name.is_empty()
                || name.contains(['/', ':', '*', ' '])
                || !name.contains('.') && name != "localhost"
        }) {
            return Err("Allowed domains are host names like example.com or *.example.com.".into());
        }
        if self.tool_overrides.len() > MAX_PATTERNS
            || self.tool_overrides.keys().any(|name| {
                name.is_empty()
                    || name.chars().count() > 256
                    || name.contains(['\r', '\n', '\0', ' '])
            })
        {
            return Err("Invalid tool override.".into());
        }
        if self.rules.len() > 4096
            || self.rules.iter().any(|rule| {
                !matches!(rule.capability.as_str(), "read" | "write")
                    || !(rule.path.starts_with('/')
                        || rule.path.starts_with("tool:")
                        || rule.path.starts_with("net:"))
            })
        {
            return Err("Invalid always-allow rule.".into());
        }
        Ok(())
    }

    /// Write the UI-owned fields into `root`, keeping everything else.
    fn apply(&self, root: &mut Map<String, Value>) {
        root.entry("version").or_insert(Value::from(1));
        root.insert("enabled".into(), Value::from(self.enabled));
        let approval = object_at(root, "approval");
        for key in APPROVAL_KEYS {
            approval.insert(
                key.into(),
                serde_json::to_value(self.approval.get(key)).expect("mode serializes"),
            );
        }
        let judge = object_at(root, "judge");
        if self.judge_model.trim().is_empty() {
            judge.insert("model".into(), Value::Null);
        } else {
            judge.insert("model".into(), Value::from(self.judge_model.trim()));
        }
        let tools = object_at(root, "tools");
        tools.insert(
            "mcp".into(),
            serde_json::to_value(self.tools_default).expect("decision serializes"),
        );
        tools.insert(
            "overrides".into(),
            serde_json::to_value(&self.tool_overrides).expect("overrides serialize"),
        );
        for (key, list) in [
            ("sensitive", &self.sensitive),
            ("protected", &self.protected),
            ("writableSupport", &self.writable_support),
        ] {
            let edit = object_at(root, key);
            edit.insert("add".into(), Value::from(list.clone()));
            edit.entry("remove").or_insert(Value::Array(Vec::new()));
        }
        let network = object_at(root, "network");
        network.insert("localBinding".into(), Value::from(self.local_binding));
        network.insert("unixSockets".into(), Value::from(self.unix_sockets.clone()));
        network.insert(
            "mode".into(),
            serde_json::to_value(self.network_mode).expect("mode serializes"),
        );
        let domains = network
            .entry("allowDomains")
            .or_insert_with(|| Value::Object(Map::new()));
        if !domains.is_object() {
            *domains = Value::Object(Map::new());
        }
        let domains = domains.as_object_mut().expect("object");
        domains.insert("add".into(), Value::from(self.allow_domains.clone()));
        domains.entry("remove").or_insert(Value::Array(Vec::new()));
        root.insert(
            "rules".into(),
            serde_json::to_value(&self.rules).expect("rules serialize"),
        );
        root.insert(
            "commands".into(),
            serde_json::to_value(&self.commands).expect("commands serialize"),
        );
    }
}

/// The object at `key`, replacing a non-object value (a bare list becomes `{ "add": … }`).
fn object_at<'a>(root: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let entry = root
        .entry(key.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        let previous = std::mem::replace(entry, Value::Object(Map::new()));
        if let Value::Array(items) = previous {
            entry
                .as_object_mut()
                .expect("just replaced")
                .insert("add".into(), Value::Array(items));
        }
    }
    entry.as_object_mut().expect("object")
}

/// The engine's two writers of the file — [`save`] (Settings) and
/// [`forget_rules`] (the host's sweep after a chat is deleted, on another
/// thread) — each read, edit and replace the whole file; one at a time, so
/// neither writes back a copy that misses the other's change. Taken inside
/// [`FileLock`], which also keeps out the Runtime's writers.
fn write_lock() -> std::sync::MutexGuard<'static, ()> {
    static WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    WRITE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The lock every writer of the permission settings file takes, the
/// Runtime's too (`protocol/vectors/permissions-lock-v1.json`;
/// `pi-runtime/policy/config.ts` `withFileLock`): `<file>.lock`, made
/// exclusively, holding `{pid, token, at, by}`; removed by its holder only.
pub(crate) const LOCK_SUFFIX: &str = ".lock";
/// A lock older than this (by `at`, else by its mtime) is stale: no writer
/// holds it that long.
pub(crate) const LOCK_STALE_MS: u64 = 10_000;
/// How often a waiting writer looks again.
pub(crate) const LOCK_POLL_MS: u64 = 10;
/// How long a writer waits on a live holder before it gives up.
pub(crate) const LOCK_TIMEOUT_MS: u64 = 15_000;

/// `<file>.lock` beside `file`.
fn lock_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(LOCK_SUFFIX);
    PathBuf::from(name)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// Whether a lock a waiting writer finds is stale: its holder is gone, or it
/// is older than [`LOCK_STALE_MS`] (by `at`, else by the file's `mtime_ms`).
pub(crate) fn lock_is_stale(
    body: Option<&Value>,
    mtime_ms: u64,
    now_ms: u64,
    alive: impl Fn(i32) -> bool,
) -> bool {
    let pid = body
        .and_then(|body| body.get("pid"))
        .and_then(Value::as_i64)
        .and_then(|pid| i32::try_from(pid).ok());
    if pid.is_some_and(|pid| !alive(pid)) {
        return true;
    }
    let at = body
        .and_then(|body| body.get("at"))
        .and_then(Value::as_u64)
        .unwrap_or(mtime_ms);
    now_ms.saturating_sub(at) > LOCK_STALE_MS
}

/// The engine's hold on the permission settings file: the in-process
/// [`write_lock`] and the cross-process `<file>.lock`; let go on drop.
struct FileLock {
    lock: PathBuf,
    token: String,
    _thread: std::sync::MutexGuard<'static, ()>,
}

impl FileLock {
    fn take(file: &Path) -> Result<Self, String> {
        let thread = write_lock();
        let lock = lock_path(file);
        let token = format!("{}-{}", std::process::id(), uuid::Uuid::new_v4().simple());
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(LOCK_TIMEOUT_MS);
        let body = serde_json::json!({
            "pid": std::process::id(),
            "token": token,
            "at": now_ms(),
            "by": "engine",
        })
        .to_string();
        loop {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&lock) {
                Ok(mut held) => {
                    use std::io::Write;
                    held.write_all(body.as_bytes())
                        .map_err(|err| err.to_string())?;
                    return Ok(Self {
                        lock,
                        token,
                        _thread: thread,
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(format!("{}: {err}", lock.display())),
            }
            let mtime = std::fs::metadata(&lock)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or_else(now_ms, |since| since.as_millis() as u64);
            let found = std::fs::read(&lock)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
            if lock_is_stale(
                found.as_ref(),
                mtime,
                now_ms(),
                crate::pi::runtime::process_alive,
            ) {
                let _ = std::fs::remove_file(&lock);
                continue;
            }
            if std::time::Instant::now() > deadline {
                return Err(format!(
                    "{} is being written by another process ({}); try again",
                    file.display(),
                    lock.display()
                ));
            }
            #[cfg(test)]
            if let Some(hook) = ON_LOCK_WAIT.lock().unwrap().take() {
                hook();
            }
            std::thread::sleep(std::time::Duration::from_millis(LOCK_POLL_MS));
        }
    }
}

#[cfg(test)]
static ON_LOCK_WAIT: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> =
    std::sync::Mutex::new(None);

impl Drop for FileLock {
    fn drop(&mut self) {
        // Only its own: a lock broken as stale is another writer's now.
        let ours = std::fs::read(&self.lock)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|body| body.get("token").and_then(Value::as_str) == Some(&self.token));
        if ours {
            let _ = std::fs::remove_file(&self.lock);
        }
    }
}

fn read_root(path: &Path) -> (Map<String, Value>, bool) {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(object)) => (object, false),
            _ => (Map::new(), true),
        },
        Err(_) => (Map::new(), false),
    }
}

pub fn load(paths: &PiRuntimePaths) -> PiPermissionSnapshot {
    let (root, unreadable) = read_root(&settings_path(paths));
    PiPermissionSnapshot {
        settings: from_json(&Value::Object(root)),
        status: status(paths),
        unreadable,
    }
}

pub fn save(
    paths: &PiRuntimePaths,
    settings: PiPermissionSettings,
) -> Result<PiPermissionSnapshot, String> {
    settings.validate()?;
    std::fs::create_dir_all(&paths.agent_dir).map_err(|err| err.to_string())?;
    let path = settings_path(paths);
    let _writing = FileLock::take(&path)?;
    let (mut root, _) = read_root(&path);
    settings.apply(&mut root);
    let bytes = serde_json::to_vec_pretty(&Value::Object(root)).map_err(|err| err.to_string())?;
    let temporary = path.with_extension("json.tmp");
    write_private(&temporary, &bytes)?;
    std::fs::rename(&temporary, &path).map_err(|err| err.to_string())?;
    Ok(load(paths))
}

/// The file's lists whose entries can be kept for one project (their
/// `project`: the repository, else the working directory, as the Runtime's
/// `projectIdentity` names it) — what "Always in <project>" writes
/// (`pi-runtime/policy/config.ts` `appendRule` / `appendCommandRule`). The
/// lists [`forget_rules`] prunes.
const PROJECT_KEYED: &[&str] = &["rules", "commands"];

/// The permission system's own directory in the agent directory, and its
/// files that belong to one chat: `<dir>/<chat file name><ext>`
/// (`protocol/vectors/permission-chat-files-v1.json`; written by the
/// Runtime's `ledgerFile`, `taintFile`, `denialsFile`, `levelFile`).
const CHAT_FILES_ROOT: &str = "cypher-permissions";
const CHAT_FILES: &[(&str, &str)] = &[
    ("ledger", ".jsonl"),
    ("taint", ".jsonl"),
    ("denials", ".jsonl"),
    ("levels", ".json"),
];

/// A chat id as the Runtime names its files: every UTF-16 unit outside ASCII
/// letters, digits, `.`, `_` and `-` becomes `_` (JavaScript's
/// `chatId.replace(/[^A-Za-z0-9._-]/g, "_")`).
fn chat_file_name(chat_id: &str) -> String {
    let mut out = String::with_capacity(chat_id.len());
    for c in chat_id.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            out.push(c);
        } else {
            out.extend(std::iter::repeat_n('_', c.len_utf16()));
        }
    }
    out
}

/// Every per-chat permission file `chat_id` can have on this device.
pub fn chat_files(paths: &PiRuntimePaths, chat_id: &str) -> Vec<PathBuf> {
    let name = chat_file_name(chat_id);
    CHAT_FILES
        .iter()
        .map(|(dir, ext)| {
            paths
                .agent_dir
                .join(CHAT_FILES_ROOT)
                .join(dir)
                .join(format!("{name}{ext}"))
        })
        .collect()
}

/// The chats something of which [`forget_chat`] would remove on this device:
/// the names of the per-chat files (a chat id as it is, for the ids the
/// engine mints — the name rule changes no character of them) and the
/// chats whose Quick-chat folder keys a lasting rule. Read once when the host
/// starts, to clean up after chats deleted while it was not watching.
pub fn chats_with_traces(paths: &PiRuntimePaths) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let root = paths.agent_dir.join(CHAT_FILES_ROOT);
    for (dir, ext) in CHAT_FILES {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(ext))
                .filter(|id| !id.is_empty())
            {
                out.insert(id.to_string());
            }
        }
    }
    let (root, unreadable) = read_root(&settings_path(paths));
    if !unreadable {
        for key in PROJECT_KEYED {
            if let Some(Value::Array(list)) = root.get(*key) {
                out.extend(list.iter().filter_map(|entry| {
                    entry
                        .get("project")
                        .and_then(Value::as_str)
                        .and_then(cypher_proto::scratch::scratch_chat_id)
                        .map(str::to_string)
                }));
            }
        }
    }
    out
}

/// What [`forget_chat`] removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Forgotten {
    /// Lasting rules ("Always in this chat").
    pub rules: usize,
    /// Per-chat files (provenance ledger, taint, denials, level).
    pub files: usize,
}

/// A deleted chat's permission traces on this device go with it (owner,
/// 12 Dec; run by the host's watch on its chat rows, [`crate::pi::forget`]):
/// its per-chat files ([`chat_files`]), and its lasting rules
/// ([`forget_rules`]). A chat that never ran here has none. Everything else
/// stays. Both parts are tried; the first error is returned after both.
pub fn forget_chat(paths: &PiRuntimePaths, chat_id: &str) -> Result<Forgotten, String> {
    let rules = forget_rules(paths, chat_id);
    let mut files = 0;
    let mut failed = None;
    for path in chat_files(paths, chat_id) {
        match std::fs::remove_file(&path) {
            Ok(()) => files += 1,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                failed.get_or_insert_with(|| format!("{}: {err}", path.display()));
            }
        }
    }
    let rules = rules?;
    match failed {
        Some(err) => Err(err),
        None => Ok(Forgotten { rules, files }),
    }
}

/// A deleted Quick chat's lasting rules: every entry of the
/// [`PROJECT_KEYED`] lists whose project is `chat_id`'s own Quick-chat
/// folder (`…/cypher-scratch/<chat id>`, by the shared rule
/// [`cypher_proto::scratch::scratch_chat_id`],
/// `protocol/vectors/scratch-folder-v1.json`) — "Always in this chat". Rules
/// of other chats, of real projects and of every project stay, as does
/// everything else in the file; a chat that is no Quick chat owns no such
/// folder, so nothing of it matches. Returns how many entries went; with none,
/// nothing is written. An unreadable file is left alone.
fn forget_rules(paths: &PiRuntimePaths, chat_id: &str) -> Result<usize, String> {
    let path = settings_path(paths);
    // No file, nothing to forget (and no folder to put a lock in).
    if !path.exists() {
        return Ok(0);
    }
    let _writing = FileLock::take(&path)?;
    let (mut root, unreadable) = read_root(&path);
    if unreadable {
        return Ok(0);
    }
    let gone = forget_chat_in(&mut root, chat_id);
    if gone == 0 {
        return Ok(0);
    }
    let bytes = serde_json::to_vec_pretty(&Value::Object(root)).map_err(|err| err.to_string())?;
    let temporary = path.with_extension("json.forget.tmp");
    write_private(&temporary, &bytes)?;
    std::fs::rename(&temporary, &path).map_err(|err| err.to_string())?;
    Ok(gone)
}

/// [`forget_rules`] on the file's root object.
fn forget_chat_in(root: &mut Map<String, Value>, chat_id: &str) -> usize {
    let owned = |entry: &Value| {
        entry
            .get("project")
            .and_then(Value::as_str)
            .and_then(cypher_proto::scratch::scratch_chat_id)
            == Some(chat_id)
    };
    let mut gone = 0;
    for key in PROJECT_KEYED {
        if let Some(Value::Array(list)) = root.get_mut(*key) {
            let before = list.len();
            list.retain(|entry| !owned(entry));
            gone += before - list.len();
        }
    }
    gone
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path).map_err(|err| err.to_string())?;
    file.write_all(bytes).map_err(|err| err.to_string())
}

/// `@landstrip/landstrip-<os>-<arch>` inside the active Runtime.
fn landstrip_binary(paths: &PiRuntimePaths) -> PathBuf {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    paths
        .current
        .join("npm/node_modules/@landstrip")
        .join(format!("landstrip-{os}-{arch}"))
        .join("bin/landstrip")
}

pub fn status(paths: &PiRuntimePaths) -> PiPermissionStatus {
    let installed = paths.current.join(EXTENSION).is_file();
    if !installed {
        return PiPermissionStatus {
            installed,
            sandbox_available: false,
            implementation: None,
            error: Some("This device's Pi Runtime has no permission control; update it.".into()),
            reviewer: None,
            problem: None,
        };
    }
    let binary = landstrip_binary(paths);
    if !binary.is_file() {
        let error = format!("Landstrip is missing ({}).", binary.display());
        return PiPermissionStatus {
            installed,
            sandbox_available: false,
            implementation: None,
            problem: Some(sandbox_problem(Some(&error), &read_host_facts(), None)),
            error: Some(error),
            reviewer: reviewer_problem(&paths.agent_dir),
        };
    }
    let (sandbox_available, implementation, error) = doctor(&binary);
    // The profile names the binary's real path (`current` is a link to a
    // version folder), as the kernel resolves it at exec.
    let problem = (!sandbox_available).then(|| {
        let real = std::fs::canonicalize(&binary).unwrap_or(binary.clone());
        sandbox_problem(error.as_deref(), &read_host_facts(), real.to_str())
    });
    PiPermissionStatus {
        installed,
        sandbox_available,
        implementation,
        error,
        reviewer: reviewer_problem(&paths.agent_dir),
        problem,
    }
}

/// What the Runtime kept about the last review that found no working reviewing model
/// (`<agent-dir>/cypher-permissions/judge-health.json` `lastFailure.says`, pi-runtime/policy/core.ts
/// `REVIEW_FAILURE_SAYS`). None when the last review answered, or nothing was kept.
pub fn reviewer_problem(agent_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(
        agent_dir
            .join("cypher-permissions")
            .join("judge-health.json"),
    )
    .ok()?;
    let health: serde_json::Value = serde_json::from_str(&text).ok()?;
    let says = health.get("lastFailure")?.get("says")?.as_str()?.trim();
    (!says.is_empty()).then(|| says.chars().take(300).collect())
}

fn doctor(binary: &Path) -> (bool, Option<String>, Option<String>) {
    let output = match std::process::Command::new(binary).arg("doctor").output() {
        Ok(output) => output,
        Err(err) => return (false, None, Some(format!("Landstrip did not start: {err}"))),
    };
    let report = doctor_report(&String::from_utf8_lossy(&output.stdout));
    let ok = output.status.success() && report.as_ref().is_some_and(|report| report.ok);
    let implementation = report
        .as_ref()
        .and_then(|report| report.implementation.clone());
    if ok {
        return (true, implementation, None);
    }
    let message = report.and_then(|report| report.message).unwrap_or_else(|| {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if stderr.is_empty() {
            "The OS sandbox does not work on this device.".into()
        } else {
            stderr
        }
    });
    (false, implementation, Some(message))
}

/// What `landstrip doctor` says: whether the OS sandbox works, its label and why not.
#[derive(Debug, PartialEq, Eq)]
struct DoctorReport {
    ok: bool,
    implementation: Option<String>,
    message: Option<String>,
}

/// `landstrip doctor`'s last stdout line, in either shape it has had: up to 0.18.x a flat
/// `{"ok":true,"platform":"macos","implementation":"seatbelt"}`; since 0.20 a Varlink reply,
/// `{"parameters":{"ok":true,"platform":"macos",...}}` ended by a NUL byte, with `error` naming a failure and no
/// `implementation`, which then comes from the platform. The Runtime reads the same report
/// (pi-runtime/policy/sandbox.ts `parseDoctorReport`); protocol/vectors/landstrip-doctor-v1.json
/// holds the cases both sides pass. None when the line is not a JSON object.
fn doctor_report(stdout: &str) -> Option<DoctorReport> {
    // A Varlink reply ends with a NUL byte.
    let stdout = stdout.replace('\0', "\n");
    let line = stdout.trim().lines().last()?;
    let top = serde_json::from_str::<Value>(line).ok()?;
    let top = top.as_object()?;
    let empty = Map::new();
    let inner = top
        .get("parameters")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    // 0.23 puts a failed probe's text in `parameters.error` (verbatim on
    // ubuntu-24.04 in landstrip-doctor-v1.json).
    let failed = text(top.get("error")).or_else(|| text(inner.get("error")));
    let ok = failed.is_none()
        && (top.get("ok") == Some(&Value::Bool(true))
            || inner.get("ok") == Some(&Value::Bool(true)));
    let platform = text(top.get("platform")).or_else(|| text(inner.get("platform")));
    let implementation = text(top.get("implementation"))
        .or_else(|| text(inner.get("implementation")))
        .or_else(|| {
            match platform.as_deref() {
                Some("macos") => Some("seatbelt"),
                Some("linux") => Some("landlock"),
                Some("windows") => Some("appcontainer"),
                _ => None,
            }
            .map(str::to_owned)
        });
    let message = text(top.get("message"))
        .or_else(|| text(inner.get("message")))
        .or_else(|| text(inner.get("context")))
        .or(failed);
    Some(DoctorReport {
        ok,
        implementation,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landstrip_doctor_reports_read_in_both_shapes() {
        let vectors: Value = serde_json::from_str(include_str!(
            "../../../../protocol/vectors/landstrip-doctor-v1.json"
        ))
        .unwrap();
        let cases = vectors["cases"].as_array().unwrap();
        assert!(cases.len() >= 8);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let got = doctor_report(case["stdout"].as_str().unwrap());
            let want = &case["report"];
            if want.is_null() {
                assert_eq!(got, None, "{name}");
                continue;
            }
            let want = DoctorReport {
                ok: want["ok"].as_bool().unwrap(),
                implementation: want["implementation"].as_str().map(str::to_owned),
                message: want["message"].as_str().map(str::to_owned),
            };
            assert_eq!(got, Some(want), "{name}");
        }
    }

    fn paths(dir: &Path) -> PiRuntimePaths {
        PiRuntimePaths {
            root: dir.join("pi-runtime"),
            current: dir.join("pi-runtime/current"),
            executable: dir.join("pi-runtime/current/bin/pi"),
            npm_executable: dir.join("pi-runtime/current/bin/npm"),
            package_dir: dir.join("pi-runtime/current/pi"),
            agent_dir: dir.join("pi-runtime/agent"),
        }
    }

    /// Owner's answer, 12 Dec (permission-card-3b): deleting a Quick chat
    /// deletes its "Always in this chat" rules; nothing else goes.
    #[test]
    fn a_deleted_quick_chat_takes_its_lasting_rules_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        let scratch = |id: &str| format!("/private/var/folders/x/T/cypher-scratch/{id}");
        let file = serde_json::json!({
            "enabled": true,
            "custom": { "kept": 1 },
            "rules": [
                { "capability": "write", "path": "/tmp/a", "createdAt": "t", "project": scratch("chat-gone") },
                { "capability": "write", "path": "/tmp/b", "createdAt": "t", "project": scratch("chat-other") },
                { "capability": "read", "path": "/tmp/c", "createdAt": "t" },
                { "capability": "read", "path": "/tmp/d", "createdAt": "t", "project": "/Users/me/chat-gone" },
                { "capability": "read", "path": "/tmp/e", "createdAt": "t", "project": format!("{}/sub", scratch("chat-gone")) }
            ],
            "commands": [
                { "match": ["git", "commit", "**"], "decision": "allow", "project": scratch("chat-gone") },
                { "match": ["npm", "install"], "decision": "allow", "project": scratch("chat-other") },
                { "match": ["make"], "decision": "allow" }
            ]
        });
        std::fs::write(settings_path(&paths), file.to_string()).unwrap();

        assert_eq!(forget_rules(&paths, "chat-gone").unwrap(), 2);
        let root: Value =
            serde_json::from_slice(&std::fs::read(settings_path(&paths)).unwrap()).unwrap();
        let kept = |key: &str, field: &str| -> Vec<String> {
            root[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry[field].to_string())
                .collect()
        };
        assert_eq!(
            kept("rules", "path"),
            [r#""/tmp/b""#, r#""/tmp/c""#, r#""/tmp/d""#, r#""/tmp/e""#],
            "another chat's, a global, a same-named real project and a folder under it stay"
        );
        assert_eq!(
            kept("commands", "match"),
            [r#"["npm","install"]"#, r#"["make"]"#]
        );
        assert_eq!(root["custom"]["kept"], 1, "the rest of the file as written");
        assert_eq!(root["enabled"], true);
        // The settings view reads the same rules.
        assert_eq!(load(&paths).settings.rules.len(), 4);

        // Again, or for a chat with none: nothing to do, nothing written.
        let stamp = std::fs::metadata(settings_path(&paths))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(forget_rules(&paths, "chat-gone").unwrap(), 0);
        assert_eq!(forget_rules(&paths, "chat-none").unwrap(), 0);
        assert_eq!(
            std::fs::metadata(settings_path(&paths))
                .unwrap()
                .modified()
                .unwrap(),
            stamp
        );
        // A missing or unreadable file is left alone.
        std::fs::write(settings_path(&paths), "{ not json").unwrap();
        assert_eq!(forget_rules(&paths, "chat-other").unwrap(), 0);
        assert_eq!(
            std::fs::read_to_string(settings_path(&paths)).unwrap(),
            "{ not json"
        );
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            forget_rules(&paths_of(empty.path()), "chat-other").unwrap(),
            0
        );
    }

    fn paths_of(dir: &Path) -> PiRuntimePaths {
        paths(dir)
    }

    /// The master switch's rule is the Runtime's
    /// (`protocol/vectors/permission-control-v1.json`, pinned on the Runtime's
    /// side by `pi-runtime/extensions/cypher-permissions.test.mjs`): through
    /// the file on disk, as Settings and the bots' gate read it.
    #[test]
    fn the_master_switch_follows_the_shared_vectors() {
        let vectors: Value = serde_json::from_str(include_str!(
            "../../../../protocol/vectors/permission-control-v1.json"
        ))
        .unwrap();
        let cases = vectors["cases"].as_array().unwrap();
        assert!(cases.len() >= 10);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let paths = paths(dir.path());
            std::fs::create_dir_all(&paths.agent_dir).unwrap();
            if let Some(file) = case["file"].as_str() {
                std::fs::write(settings_path(&paths), file).unwrap();
            }
            let enabled = case["enabled"].as_bool().unwrap();
            assert_eq!(load(&paths).settings.enabled, enabled, "{name}");
            assert_eq!(control_enabled_on(&paths), enabled, "{name}");
        }
    }

    /// The per-chat files' places and the name rule are the Runtime's
    /// (`protocol/vectors/permission-chat-files-v1.json`, pinned on the
    /// Runtime's side by `pi-runtime/policy/chat-files.test.mjs`).
    #[test]
    fn chat_files_follow_the_shared_table() {
        let table: Value = serde_json::from_str(include_str!(
            "../../../../protocol/vectors/permission-chat-files-v1.json"
        ))
        .unwrap();
        assert_eq!(table["root"], CHAT_FILES_ROOT);
        let files: Vec<(String, String)> = table["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["dir"].as_str().unwrap().to_string(),
                    row["ext"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(
            files,
            CHAT_FILES
                .iter()
                .map(|(d, e)| (d.to_string(), e.to_string()))
                .collect::<Vec<_>>()
        );
        let names = table["names"].as_array().unwrap();
        assert!(names.len() >= 6);
        for row in names {
            let id = row["chatId"].as_str().unwrap();
            assert_eq!(chat_file_name(id), row["file"].as_str().unwrap(), "{id}");
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        assert_eq!(
            chat_files(&paths, "a/b"),
            [
                "ledger/a_b.jsonl",
                "taint/a_b.jsonl",
                "denials/a_b.jsonl",
                "levels/a_b.json"
            ]
            .map(|rel| paths.agent_dir.join("cypher-permissions").join(rel))
        );
    }

    /// Owner's answer, 12 Dec (permission-card-3c): a deleted chat's
    /// provenance log goes with it, any chat, and its other per-chat
    /// permission files with it; other chats' files and every lasting rule
    /// but a Quick chat's own "Always in this chat" stay.
    #[test]
    fn a_deleted_chat_takes_its_permission_files_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        let root = paths.agent_dir.join("cypher-permissions");
        let put = |rel: &str| {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{}\n").unwrap();
        };
        // The deleted chat (a project chat, no Quick chat) has all four.
        for rel in [
            "ledger/chat-gone.jsonl",
            "taint/chat-gone.jsonl",
            "denials/chat-gone.jsonl",
            "levels/chat-gone.json",
        ] {
            put(rel);
        }
        let others = [
            "ledger/chat-other.jsonl",
            "taint/chat-other.jsonl",
            "levels/chat-other.json",
            "ledger/chat-gone.jsonl.bak",
            "ledger/chat-gone-2.jsonl",
            "levels/chat-gone.jsonl",
            "grants/chat-gone.jsonl",
            "judge-health.json",
            "home-index.json",
        ];
        for rel in others {
            put(rel);
        }
        let scratch = |id: &str| format!("/private/var/folders/x/T/cypher-scratch/{id}");
        std::fs::write(
            settings_path(&paths),
            serde_json::json!({
                "enabled": true,
                "rules": [
                    { "capability": "write", "path": "/tmp/a", "createdAt": "t", "project": "/Users/me/src/app" },
                    { "capability": "write", "path": "/tmp/b", "createdAt": "t", "project": scratch("chat-quick") },
                    { "capability": "write", "path": "/tmp/c", "createdAt": "t" }
                ],
                "commands": [{ "match": ["make"], "decision": "allow", "project": "/Users/me/src/app" }]
            })
            .to_string(),
        )
        .unwrap();
        let settings_before = std::fs::read(settings_path(&paths)).unwrap();

        assert_eq!(
            forget_chat(&paths, "chat-gone").unwrap(),
            Forgotten { rules: 0, files: 4 }
        );
        for (dir, ext) in CHAT_FILES {
            assert!(!root.join(dir).join(format!("chat-gone{ext}")).exists());
        }
        for rel in others {
            assert!(root.join(rel).exists(), "{rel} stays");
        }
        assert_eq!(
            std::fs::read(settings_path(&paths)).unwrap(),
            settings_before,
            "a project chat's lasting rules stay; the file is not rewritten"
        );
        // Again: nothing left, nothing to do.
        assert_eq!(
            forget_chat(&paths, "chat-gone").unwrap(),
            Forgotten::default()
        );

        // A Quick chat: its "Always in this chat" rule and its log go together.
        put("ledger/chat-quick.jsonl");
        assert_eq!(
            forget_chat(&paths, "chat-quick").unwrap(),
            Forgotten { rules: 1, files: 1 }
        );
        assert_eq!(load(&paths).settings.rules.len(), 2);
        assert!(root.join("ledger/chat-other.jsonl").exists());

        // A per-chat path that is a directory is not a file of ours: kept,
        // reported, and the rest still removed.
        put("ledger/chat-odd.jsonl");
        std::fs::create_dir_all(root.join("levels/chat-odd.json")).unwrap();
        assert!(forget_chat(&paths, "chat-odd").is_err());
        assert!(!root.join("ledger/chat-odd.jsonl").exists());
        assert!(root.join("levels/chat-odd.json").is_dir());

        // No agent directory at all: nothing to do.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            forget_chat(&paths_of(empty.path()), "chat-gone").unwrap(),
            Forgotten::default()
        );
    }

    #[test]
    fn the_chats_with_traces_are_the_file_names_and_the_quick_chat_rules() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        assert!(chats_with_traces(&paths).is_empty());
        let root = paths.agent_dir.join("cypher-permissions");
        for rel in [
            "ledger/a.jsonl",
            "taint/b.jsonl",
            "denials/c.jsonl",
            "levels/d.json",
            "levels/e.jsonl",
            "grants/f.jsonl",
            "ledger/.jsonl",
        ] {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        std::fs::write(
            settings_path(&paths),
            serde_json::json!({
                "commands": [
                    { "match": ["make"], "decision": "allow", "project": "/tmp/cypher-scratch/q" },
                    { "match": ["make"], "decision": "allow", "project": "/Users/me/q" }
                ]
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            chats_with_traces(&paths).into_iter().collect::<Vec<_>>(),
            ["a", "b", "c", "d", "q"]
        );
    }

    #[test]
    fn a_missing_file_reads_as_the_extension_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = load(&paths(dir.path()));
        assert_eq!(snapshot.settings, PiPermissionSettings::default());
        assert_eq!(
            snapshot.settings.approval.external_write,
            ApprovalMode::Assisted
        );
        assert!(snapshot.settings.enabled, "on by default");
        assert!(control_enabled_on(&paths(dir.path())), "no file: on");
        assert!(!snapshot.unreadable);
        assert!(!snapshot.status.installed);
    }

    #[test]
    fn the_master_switch_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        std::fs::write(
            settings_path(&paths),
            r#"{ "enabled": "yes", "custom": 1 }"#,
        )
        .unwrap();
        assert!(load(&paths).settings.enabled, "only false turns it off");
        let mut settings = load(&paths).settings;
        settings.enabled = false;
        save(&paths, settings).unwrap();
        let root: Value =
            serde_json::from_slice(&std::fs::read(settings_path(&paths)).unwrap()).unwrap();
        assert_eq!(root["enabled"], false, "the owner's off is saved");
        assert!(!load(&paths).settings.enabled);
        assert!(!control_enabled_on(&paths));
        let mut settings = load(&paths).settings;
        settings.enabled = true;
        save(&paths, settings).unwrap();
        let root: Value =
            serde_json::from_slice(&std::fs::read(settings_path(&paths)).unwrap()).unwrap();
        assert_eq!(root["enabled"], true);
        assert_eq!(root["custom"], 1);
        assert!(load(&paths).settings.enabled);
        let mut settings = load(&paths).settings;
        settings.enabled = false;
        save(&paths, settings).unwrap();
        assert!(!load(&paths).settings.enabled);
    }

    #[test]
    fn saving_keeps_what_the_ui_does_not_own() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        std::fs::write(
            settings_path(&paths),
            r#"{
              "levels": { "standard": { "external": { "write": "deny" } } },
              "sensitive": { "add": ["**/a.yaml"], "remove": ["~/.npmrc"] },
              "protected": ["<root>/Makefile"],
              "approval": { "external.write": "ask", "sensitive.read": "ask" },
              "custom": 1
            }"#,
        )
        .unwrap();
        let mut settings = load(&paths).settings;
        assert_eq!(settings.approval.external_write, ApprovalMode::Ask);
        assert_eq!(settings.approval.sensitive_read, ApprovalMode::Ask);
        assert_eq!(
            settings.approval.escalate,
            ApprovalMode::Assisted,
            "a key the file leaves out is the model's"
        );
        assert_eq!(settings.sensitive, vec!["**/a.yaml".to_string()]);
        assert_eq!(settings.protected, vec!["<root>/Makefile".to_string()]);
        settings.sensitive.push("**/b.yaml".into());
        settings
            .tool_overrides
            .insert("mcp:github".into(), ToolDecision::Elevate);
        settings.judge_model = "openai/gpt-6-mini".into();
        settings.network_mode = NetworkMode::Filtered;
        settings.allow_domains.push("*.example.com".into());
        save(&paths, settings).unwrap();

        let root: Value =
            serde_json::from_slice(&std::fs::read(settings_path(&paths)).unwrap()).unwrap();
        assert_eq!(root["levels"]["standard"]["external"]["write"], "deny");
        assert_eq!(root["sensitive"]["remove"], serde_json::json!(["~/.npmrc"]));
        assert_eq!(
            root["sensitive"]["add"],
            serde_json::json!(["**/a.yaml", "**/b.yaml"])
        );
        assert_eq!(
            root["protected"]["add"],
            serde_json::json!(["<root>/Makefile"])
        );
        assert_eq!(root["tools"]["overrides"]["mcp:github"], "elevate");
        assert_eq!(root["judge"]["model"], "openai/gpt-6-mini");
        assert_eq!(root["approval"]["sensitive.read"], "ask");
        assert_eq!(root["approval"]["network"], "assisted");
        assert_eq!(root["network"]["mode"], "filtered");
        assert_eq!(
            root["network"]["allowDomains"]["add"],
            serde_json::json!(["*.example.com"])
        );
        assert_eq!(root["custom"], 1);
        assert_eq!(
            load(&paths).settings.network_mode,
            NetworkMode::Filtered,
            "round-trips"
        );
    }

    #[test]
    fn invalid_settings_are_rejected() {
        assert!(PiPermissionSettings::default().validate().is_ok());
        let mut settings = PiPermissionSettings::default();
        settings.sensitive.push("!**/.env".into());
        assert!(settings.validate().is_err());
        let mut settings = PiPermissionSettings::default();
        settings.allow_domains.push("https://example.com".into());
        assert!(settings.validate().is_err());
        let mut settings = PiPermissionSettings::default();
        settings.rules.push(PermissionRule {
            capability: "write".into(),
            path: "relative".into(),
            created_at: String::new(),
            project: None,
        });
        assert!(settings.validate().is_err());
    }

    #[test]
    fn command_rules_round_trip_and_bad_ones_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        std::fs::write(
            settings_path(&paths),
            r#"{
              "commands": [
                { "match": ["git", "push", "**"], "decision": "allow", "label": "Push", "createdAt": "t" },
                { "match": ["bash", "-c", "**"], "decision": "allow" },
                { "match": ["source", "**"], "decision": "allow" },
                { "match": ["kubectl", "delete", "**"], "decision": "deny" }
              ],
              "approval": { "escalate": "ask" }
            }"#,
        )
        .unwrap();
        let mut settings = load(&paths).settings;
        assert_eq!(
            settings
                .commands
                .iter()
                .map(|rule| rule.pattern[0].as_str())
                .collect::<Vec<_>>(),
            ["git", "kubectl"],
            "a rule on a shell, or a builtin that runs scripts, is dropped"
        );
        assert_eq!(
            settings.approval.escalate,
            ApprovalMode::Ask,
            "the user's file can keep it to a human"
        );
        settings.commands.remove(1);
        save(&paths, settings).unwrap();
        let root: Value =
            serde_json::from_slice(&std::fs::read(settings_path(&paths)).unwrap()).unwrap();
        assert_eq!(
            root["commands"],
            serde_json::json!([{ "match": ["git", "push", "**"], "decision": "allow", "label": "Push", "createdAt": "t" }])
        );
        assert_eq!(root["approval"]["escalate"], "ask");

        for pattern in [
            vec!["**"],
            vec!["git*", "push"],
            vec!["/bin/bash", "-c"],
            vec!["cd", "x"],
            vec![""],
        ] {
            let mut settings = PiPermissionSettings::default();
            settings.commands.push(CommandRule {
                pattern: pattern.iter().map(|word| word.to_string()).collect(),
                decision: CommandDecision::Allow,
                label: None,
                sha256: None,
                created_at: String::new(),
                project: None,
                env: Vec::new(),
                acknowledge_danger: false,
            });
            assert!(settings.validate().is_err(), "{pattern:?}");
        }
    }

    #[test]
    fn project_rules_variables_and_acknowledged_dangers_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        let commands = serde_json::json!([
            { "match": ["scripts/dev-app.sh", "**"], "decision": "allow", "project": "/r/app", "env": ["DEV"], "sha256": "a".repeat(64) },
            { "match": ["git", "push", "origin", "main"], "decision": "allow", "acknowledgeDanger": true }
        ]);
        let rules = serde_json::json!([{ "capability": "write", "path": "/x", "createdAt": "t", "project": "/r/app" }]);
        std::fs::write(
            settings_path(&paths),
            serde_json::to_vec(&serde_json::json!({
                "commands": commands,
                "rules": rules,
                "rulesVersion": 2,
                "protectedTargets": { "add": ["staging"] },
                "inspect": [["make", "help"]]
            }))
            .unwrap(),
        )
        .unwrap();
        let settings = load(&paths).settings;
        assert_eq!(settings.commands[0].project.as_deref(), Some("/r/app"));
        assert_eq!(settings.commands[0].env, ["DEV"]);
        assert!(settings.commands[1].acknowledge_danger);
        save(&paths, settings).unwrap();
        let root: Value =
            serde_json::from_slice(&std::fs::read(settings_path(&paths)).unwrap()).unwrap();
        assert_eq!(
            root["commands"], commands,
            "nothing the extension wrote is lost"
        );
        assert_eq!(root["rules"], rules);
        assert_eq!(root["rulesVersion"], 2);
        assert_eq!(root["protectedTargets"]["add"][0], "staging");
        assert_eq!(root["inspect"][0][1], "help");

        let mut bad = PiPermissionSettings::default();
        bad.commands.push(CommandRule {
            pattern: vec!["make".into()],
            decision: CommandDecision::Allow,
            label: None,
            sha256: None,
            created_at: String::new(),
            project: None,
            env: vec!["NOT A NAME".into()],
            acknowledge_danger: false,
        });
        assert!(bad.validate().is_err());
    }

    #[test]
    fn a_runtime_without_landstrip_reports_why() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        std::fs::create_dir_all(paths.current.join("extensions")).unwrap();
        std::fs::write(paths.current.join(EXTENSION), "").unwrap();
        let status = status(&paths);
        assert!(status.installed);
        assert!(!status.sandbox_available);
        assert!(status.error.unwrap().contains("Landstrip is missing"));
        assert_eq!(status.reviewer, None);
    }

    #[test]
    fn the_last_review_without_a_working_model_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        std::fs::create_dir_all(paths.current.join("extensions")).unwrap();
        std::fs::write(paths.current.join(EXTENSION), "").unwrap();
        let health = paths.agent_dir.join("cypher-permissions");
        std::fs::create_dir_all(&health).unwrap();
        std::fs::write(
            health.join("judge-health.json"),
            r#"{"lastFailure":{"at":"2026-12-11T20:00:00Z","cause":"none","says":"No working reviewing model: requests go to you."}}"#,
        )
        .unwrap();
        assert_eq!(
            status(&paths).reviewer.as_deref(),
            Some("No working reviewing model: requests go to you.")
        );
        // A review that answered clears it (the Runtime writes `{}`); garbage reads as nothing.
        std::fs::write(health.join("judge-health.json"), "{}").unwrap();
        assert_eq!(status(&paths).reviewer, None);
        std::fs::write(health.join("judge-health.json"), "not json").unwrap();
        assert_eq!(reviewer_problem(&paths.agent_dir), None);
        // Older clients: the field is left out when there is nothing to say.
        let json = serde_json::to_value(status(&paths)).unwrap();
        assert!(json.get("reviewer").is_none());
    }

    /// Settings' save and the sweep's rule pruning run on different threads
    /// and each rewrite the whole file: neither may write back a copy that
    /// misses the other's change. Both start together on every round; whatever
    /// the order, the save's switch and the pruning both land. (Without the
    /// lock, a pruning that read before the save wrote puts the old switch
    /// back; this catches that order when it happens, it cannot force it.)
    #[test]
    fn save_and_rule_pruning_never_drop_each_others_change() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        let quick = "/private/var/folders/x/T/cypher-scratch/chat-quick";
        let project = "/Users/me/src/app";
        for round in 0..200 {
            std::fs::write(
                settings_path(&paths),
                serde_json::json!({
                    "enabled": false,
                    "rules": [
                        { "capability": "write", "path": "/tmp/q", "createdAt": "t", "project": quick },
                        { "capability": "write", "path": "/tmp/p", "createdAt": "t", "project": project }
                    ]
                })
                .to_string(),
            )
            .unwrap();
            // What Settings saves: the switch on, the Quick chat's rule
            // already gone from its view (so either order ends the same).
            let mut settings = load(&paths).settings;
            settings.enabled = true;
            settings
                .rules
                .retain(|rule| rule.project.as_deref() != Some(quick));
            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                let pruning = scope.spawn(|| {
                    start.wait();
                    forget_rules(&paths, "chat-quick").unwrap()
                });
                start.wait();
                save(&paths, settings).unwrap();
                assert!(pruning.join().unwrap() <= 1);
            });
            let root: Value =
                serde_json::from_slice(&std::fs::read(settings_path(&paths)).unwrap()).unwrap();
            assert_eq!(
                root["enabled"], true,
                "round {round}: the save's switch kept"
            );
            assert_eq!(
                root["rules"].as_array().unwrap().len(),
                1,
                "round {round}: only the project rule left"
            );
            assert_eq!(root["rules"][0]["project"], project);
        }
    }

    /// One lock for every writer of permissions.json, the Runtime's too
    /// (permission-runtime-gaps item 11): the vector's constants and stale
    /// rule, a lock the Runtime holds waited for, a stale one broken, and
    /// writers interleaving without losing an edit.
    #[test]
    fn the_settings_file_lock_is_the_shared_protocol() {
        let vector: Value = serde_json::from_str(include_str!(
            "../../../../protocol/vectors/permissions-lock-v1.json"
        ))
        .unwrap();
        assert_eq!(vector["suffix"], LOCK_SUFFIX);
        assert_eq!(vector["staleMs"], LOCK_STALE_MS);
        assert_eq!(vector["pollMs"], LOCK_POLL_MS);
        assert_eq!(vector["timeoutMs"], LOCK_TIMEOUT_MS);
        for case in vector["cases"].as_array().unwrap() {
            let lock = (!case["lock"].is_null()).then(|| case["lock"].clone());
            let mtime = case["mtime"]
                .as_u64()
                .or_else(|| case["lock"]["at"].as_u64())
                .unwrap_or(0);
            let alive = case["alive"].as_bool().unwrap();
            assert_eq!(
                lock_is_stale(lock.as_ref(), mtime, case["now"].as_u64().unwrap(), |_| {
                    alive
                }),
                case["stale"].as_bool().unwrap(),
                "{}",
                case["name"]
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let paths = paths(dir.path());
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        let file = settings_path(&paths);
        let lock = lock_path(&file);
        assert_eq!(lock.file_name().unwrap(), "permissions.json.lock");
        // The Runtime holds it (a live pid: this process) and writes before
        // letting go; Settings' save waits, then keeps what it wrote. (A key
        // Settings doesn't own: its save sets `rules` and `commands` from the
        // owner's list, the report's open item.)
        std::fs::write(&file, r#"{ "version": 1 }"#).unwrap();
        std::fs::write(
            &lock,
            serde_json::json!({ "pid": std::process::id(), "token": "runtime-token", "at": now_ms(), "by": "runtime" }).to_string(),
        )
        .unwrap();
        let waited = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let (file, lock, waited) = (file.clone(), lock.clone(), waited.clone());
            *ON_LOCK_WAIT.lock().unwrap() = Some(Box::new(move || {
                waited.store(true, std::sync::atomic::Ordering::SeqCst);
                std::fs::write(&file, r#"{ "version": 1, "runtimeKey": "runtime" }"#).unwrap();
                std::fs::remove_file(&lock).unwrap();
            }));
        }
        let mut settings = load(&paths).settings;
        settings.enabled = false;
        save(&paths, settings).unwrap();
        assert!(
            waited.load(std::sync::atomic::Ordering::SeqCst),
            "waited for the Runtime"
        );
        let root: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(root["runtimeKey"], "runtime", "the Runtime's write kept");
        assert_eq!(root["enabled"], false);
        assert!(!lock.exists(), "the engine let go");
        // A dead holder's lock is broken at once.
        std::fs::write(
            &lock,
            serde_json::json!({ "pid": 999_999_999, "token": "gone", "at": now_ms(), "by": "runtime" }).to_string(),
        )
        .unwrap();
        save(&paths, load(&paths).settings).unwrap();
        assert!(!lock.exists());
        // Writers on several threads interleave with a writer that edits the
        // file under the lock as the Runtime does; no edit is lost.
        let writers: Vec<_> = (0..4)
            .map(|n| {
                let file = file.clone();
                std::thread::spawn(move || {
                    for i in 0..10 {
                        let _held = FileLock::take(&file).unwrap();
                        let (mut root, _) = read_root(&file);
                        let list = root
                            .entry("commands")
                            .or_insert_with(|| Value::Array(Vec::new()));
                        list.as_array_mut()
                            .unwrap()
                            .push(serde_json::json!({ "by": n, "i": i }));
                        std::fs::write(&file, serde_json::to_vec(&Value::Object(root)).unwrap())
                            .unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let root: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(root["commands"].as_array().unwrap().len(), 40);
        assert_eq!(root["runtimeKey"], "runtime");
    }

    /// Keep Rust's `DEFAULT_SENSITIVE` in exact lockstep with the Runtime's
    /// `DEFAULT_SENSITIVE` in `pi-runtime/policy/config.ts`.
    #[test]
    fn default_sensitive_patterns_match_runtime_config() {
        let source = include_str!("../../../../pi-runtime/policy/config.ts");
        let start = source
            .find("export const DEFAULT_SENSITIVE: readonly string[] = [")
            .expect("DEFAULT_SENSITIVE declaration");
        let rest = &source[start..];
        let body_start = rest.find('[').unwrap() + 1;
        let body_end = rest[body_start..].find("];").unwrap() + body_start;
        let runtime_patterns: Vec<String> = rest[body_start..body_end]
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                if !trimmed.starts_with('"') {
                    return None;
                }
                let inner = trimmed.trim_end_matches(',');
                serde_json::from_str::<String>(inner).ok()
            })
            .collect();
        let rust_patterns: Vec<String> =
            DEFAULT_SENSITIVE.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(rust_patterns, runtime_patterns);
    }

    #[test]
    fn built_in_sensitive_matcher_blocks_secrets_and_respects_exceptions() {
        let home = Path::new("/Users/tester");

        // Sensitive files anywhere in a granted folder.
        for path in [
            "/tmp/shots/.env",
            "/tmp/shots/sub/.env.local",
            "/tmp/shots/prod.env",
            "/tmp/shots/server.pem",
            "/tmp/shots/private.key",
            "/tmp/shots/id_rsa",
            "/tmp/shots/id_ed25519",
            "/tmp/shots/id_ecdsa",
            "/tmp/shots/cert.p12",
            "/tmp/shots/cert.pfx",
            "/tmp/shots/app.keystore",
            "/tmp/shots/app.jks",
            "/tmp/shots/.envrc",
            "/tmp/shots/AuthKey.p8",
            "/tmp/shots/.dev.vars",
            "/tmp/shots/service-account-prod.json",
            "/tmp/shots/gcp-service-account.json",
            "/Users/tester/.ssh/id_rsa",
            "/Users/tester/.aws/credentials",
            "/Users/tester/.gnupg/secring.gpg",
            "/Users/tester/.kube/config",
            "/Users/tester/Library/Keychains/login.keychain-db",
            "/Users/tester/.config/gh/hosts.yml",
            "/Users/tester/.cypher/orgs/org1/user1/docs.sqlite3",
        ] {
            assert!(
                matching_sensitive_pattern(Path::new(path), home, None).is_some(),
                "expected sensitive: {path}"
            );
        }

        // Ordinary files and explicit safe template exceptions.
        for path in [
            "/tmp/shots/screenshot.png",
            "/tmp/shots/notes.md",
            "/tmp/shots/.env.example",
            "/tmp/shots/.env.sample",
            "/tmp/shots/.env.template",
            "/tmp/shots/dev.example.env",
            "/tmp/shots/dev.sample.env",
            "/Users/tester/.cypher/worktrees/demo/wt-1/shot.png",
        ] {
            assert_eq!(
                matching_sensitive_pattern(Path::new(path), home, None),
                None,
                "expected allowed: {path}"
            );
        }

        // Workspace's own folder under ~/.cypher/orgs skips the broad orgs/**
        // pattern for normal files, but still catches .env inside it.
        let bot_dir = Path::new("/Users/tester/.cypher/orgs/org1/user1/bots/b1");
        assert_eq!(
            matching_sensitive_pattern(&bot_dir.join("notes.md"), home, Some(bot_dir)),
            None
        );
        assert!(matching_sensitive_pattern(&bot_dir.join(".env"), home, Some(bot_dir)).is_some());
    }
}
