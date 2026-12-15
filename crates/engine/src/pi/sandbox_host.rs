//! Why Landstrip cannot sandbox on this host, and the one command that fixes
//! it when there is one: the engine's twin of
//! `pi-runtime/policy/sandbox-host.ts` (docs/development/linux-userns-sandbox.md).
//!
//! Since Landstrip 0.20 every Linux launch runs in new user, PID and mount
//! namespaces and fails closed without them. Ubuntu 23.10+ sets
//! `kernel.apparmor_restrict_unprivileged_userns=1`, which moves an unconfined
//! program that creates a user namespace into a profile without capabilities
//! there, so Landstrip's probe fails ("deny namespace setgroups: Permission
//! denied"). Ubuntu's supported fix is an AppArmor profile with the `userns`
//! rule for the one binary.
//!
//! The reason comes from a table of host facts (sysctl files any user can
//! read) and the stage `doctor` failed in. Both sides pass
//! `protocol/vectors/sandbox-host-v1.json`, whose `problem` objects are also
//! the exact JSON the phone decodes.

use serde::{Deserialize, Serialize};

/// What the host says about user namespaces: each sysctl's trimmed text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostFacts {
    pub platform: String,
    /// `kernel.apparmor_restrict_unprivileged_userns` (Ubuntu 23.10+).
    pub restrict_userns: Option<String>,
    /// `user.max_user_namespaces`.
    pub max_user_namespaces: Option<String>,
    /// `kernel.unprivileged_userns_clone` (Debian's switch).
    pub unprivileged_userns_clone: Option<String>,
}

/// Why this device can't sandbox, for Settings → Permissions on the desktop
/// and the phone (`PiPermissionStatus.problem`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxProblem {
    /// `userns-apparmor` | `userns-disabled` | `userns-blocked` | `landlock` | `other`.
    pub reason: String,
    /// One or two sentences: exactly why this host can't sandbox.
    pub why: String,
    /// One line to paste in a terminal (needs sudo once); absent when no
    /// scoped fix exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The one line that turns user namespaces back on where this system
    /// turns them off (`userns-disabled`): a sysctl for the whole system,
    /// every program and not only Landstrip, which Settings labels as such.
    /// Its own field, so a client that only knows `command` (whose words
    /// promise a fix scoped to Landstrip) shows nothing rather than that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_command: Option<String>,
}

#[derive(Clone, Copy)]
enum Stage {
    Namespace,
    Landlock,
}

impl Stage {
    fn matches(self, error: &str) -> bool {
        let error = error.to_ascii_lowercase();
        match self {
            Stage::Namespace => ["namespace", "setgroups", "uid_map", "gid_map"]
                .iter()
                .any(|word| error.contains(word)),
            Stage::Landlock => error.contains("landlock"),
        }
    }
}

#[derive(Clone, Copy)]
enum Fact {
    RestrictUserns,
    MaxUserNamespaces,
    UnprivilegedUsernsClone,
}

impl Fact {
    fn read(self, facts: &HostFacts) -> Option<&str> {
        match self {
            Fact::RestrictUserns => facts.restrict_userns.as_deref(),
            Fact::MaxUserNamespaces => facts.max_user_namespaces.as_deref(),
            Fact::UnprivilegedUsernsClone => facts.unprivileged_userns_clone.as_deref(),
        }
    }
}

/// A reason, the stage `doctor` failed in, and the fact that must read a value.
type Row = (&'static str, Stage, Option<(Fact, &'static str)>);

/// First match wins; Linux only (other platforms read `other`).
const ROWS: &[Row] = &[
    (
        "userns-apparmor",
        Stage::Namespace,
        Some((Fact::RestrictUserns, "1")),
    ),
    (
        "userns-disabled",
        Stage::Namespace,
        Some((Fact::MaxUserNamespaces, "0")),
    ),
    (
        "userns-disabled",
        Stage::Namespace,
        Some((Fact::UnprivilegedUsernsClone, "0")),
    ),
    ("userns-blocked", Stage::Namespace, None),
    ("landlock", Stage::Landlock, None),
];

/// The system-wide switches that turn user namespaces off: the fact, its
/// sysctl key, the value that is off and the value that turns it back on
/// (`user.max_user_namespaces`: 15000, the value Red Hat documents for
/// turning them back on; Debian's `kernel.unprivileged_userns_clone`: 1).
const SWITCHES: &[(Fact, &str, &str, &str)] = &[
    (
        Fact::MaxUserNamespaces,
        "user.max_user_namespaces",
        "0",
        "15000",
    ),
    (
        Fact::UnprivilegedUsernsClone,
        "kernel.unprivileged_userns_clone",
        "0",
        "1",
    ),
];

/// Where [`sysctl_command`] writes its settings, so they hold after a reboot.
pub const SYSCTL_FILE: &str = "/etc/sysctl.d/99-cypher-userns.conf";

/// One line that turns on every switch in [`SWITCHES`] that reads off here,
/// for good: written to [`SYSCTL_FILE`], then loaded. `None` when none does.
pub fn sysctl_command(facts: &HostFacts) -> Option<String> {
    let lines: Vec<String> = SWITCHES
        .iter()
        .filter(|(fact, _, off, _)| fact.read(facts) == Some(*off))
        .map(|(_, key, _, on)| format!("'{key}={on}'"))
        .collect();
    (!lines.is_empty()).then(|| {
        format!(
            "printf '%s\\n' {} | sudo tee {SYSCTL_FILE} >/dev/null && sudo sysctl -p {SYSCTL_FILE}",
            lines.join(" ")
        )
    })
}

fn why(reason: &str, error: &str) -> String {
    match reason {
        "userns-apparmor" => "Ubuntu's AppArmor setting kernel.apparmor_restrict_unprivileged_userns=1 keeps programs from using user namespaces, which Landstrip's sandbox needs.".into(),
        "userns-disabled" => "This system turns user namespaces off (user.max_user_namespaces=0 or kernel.unprivileged_userns_clone=0), and Landstrip's sandbox needs them. Only an administrator can turn them on, for the whole system.".into(),
        "userns-blocked" => format!("Landstrip's sandbox could not create a user namespace here, for example inside a container that forbids it ({error})."),
        "landlock" => format!("This kernel's Landlock is missing or too old for Landstrip, which needs Landlock ABI 6 (Linux 6.12 or newer) ({error})."),
        _ => format!("{error}."),
    }
}

/// Why `doctor` failed here, and the fix command when the reason has a
/// scoped one.
pub fn sandbox_problem(
    error: Option<&str>,
    facts: &HostFacts,
    binary: Option<&str>,
) -> SandboxProblem {
    let trimmed = error.unwrap_or("").trim();
    let said = trimmed.strip_suffix('.').unwrap_or(trimmed);
    let said = if said.is_empty() {
        "the OS sandbox does not work"
    } else {
        said
    };
    let reason = if facts.platform == "linux" {
        ROWS.iter()
            .find(|(_, stage, fact)| {
                stage.matches(said)
                    && fact.is_none_or(|(fact, want)| fact.read(facts) == Some(want))
            })
            .map(|(reason, _, _)| *reason)
    } else {
        None
    }
    .unwrap_or("other");
    let command = (reason == "userns-apparmor")
        .then(|| binary.and_then(apparmor_command))
        .flatten();
    let system_command = (reason == "userns-disabled")
        .then(|| sysctl_command(facts))
        .flatten();
    SandboxProblem {
        reason: reason.into(),
        why: why(reason, said),
        command,
        system_command,
    }
}

/// Reads the facts on this host; a missing file is an absent fact.
pub fn read_host_facts() -> HostFacts {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    if platform != "linux" {
        return HostFacts {
            platform: platform.into(),
            ..HostFacts::default()
        };
    }
    let read = |path: &str| {
        std::fs::read_to_string(path)
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    HostFacts {
        platform: platform.into(),
        restrict_userns: read("/proc/sys/kernel/apparmor_restrict_unprivileged_userns"),
        max_user_namespaces: read("/proc/sys/user/max_user_namespaces"),
        unprivileged_userns_clone: read("/proc/sys/kernel/unprivileged_userns_clone"),
    }
}

/// Characters a path may have to go into both a quoted AppArmor rule and a
/// single-quoted shell word.
fn safe_path(path: &str) -> bool {
    path.starts_with('/')
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._@+=:/ -".contains(c))
        && !path.split('/').any(|part| part == "." || part == "..")
}

/// The AppArmor attachment for a Landstrip binary: its real path, with the
/// version folder of a Runtime install (`…/pi-runtime/versions/<version>/…`)
/// as `*` so the profile still attaches after a Runtime update. None for a
/// path the profile can't name safely.
pub fn apparmor_attachment(binary: &str) -> Option<String> {
    if !safe_path(binary) {
        return None;
    }
    let mut parts: Vec<&str> = binary.split('/').collect();
    let mut index = 1;
    while index + 2 < parts.len() {
        if parts[index - 1] == "pi-runtime" && parts[index] == "versions" {
            parts[index + 1] = "*";
        }
        index += 1;
    }
    Some(parts.join("/"))
}

/// `cypher-landstrip-` and the attachment's FNV-1a 32-bit hash.
pub fn apparmor_profile_name(attachment: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in attachment.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("cypher-landstrip-{hash:08x}")
}

/// One line that installs and loads the scoped profile (sandbox-host.ts
/// `apparmorCommand`).
pub fn apparmor_command(binary: &str) -> Option<String> {
    let attachment = apparmor_attachment(binary)?;
    let name = apparmor_profile_name(&attachment);
    let lines = [
        "abi <abi/4.0>,".to_owned(),
        "include <tunables/global>".to_owned(),
        format!("profile {name} \"{attachment}\" flags=(unconfined) {{"),
        "  userns,".to_owned(),
        "}".to_owned(),
    ];
    let words: Vec<String> = lines.iter().map(|line| format!("'{line}'")).collect();
    Some(format!(
        "printf '%s\\n' {} | sudo tee /etc/apparmor.d/{name} >/dev/null && sudo apparmor_parser -r /etc/apparmor.d/{name}",
        words.join(" ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn vectors() -> Value {
        serde_json::from_str(include_str!(
            "../../../../protocol/vectors/sandbox-host-v1.json"
        ))
        .unwrap()
    }

    #[test]
    fn sandbox_host_vectors_cases() {
        let vectors = vectors();
        let cases = vectors["cases"].as_array().unwrap();
        assert!(cases.len() >= 12);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let fact = |key: &str| case["facts"][key].as_str().map(str::to_owned);
            let facts = HostFacts {
                platform: case["platform"].as_str().unwrap().into(),
                restrict_userns: fact("restrictUserns"),
                max_user_namespaces: fact("maxUserNamespaces"),
                unprivileged_userns_clone: fact("unprivilegedUsernsClone"),
            };
            let got = sandbox_problem(case["error"].as_str(), &facts, case["binary"].as_str());
            // The exact JSON the phone decodes.
            assert_eq!(
                serde_json::to_value(&got).unwrap(),
                case["problem"],
                "{name}"
            );
        }
    }

    #[test]
    fn sandbox_host_vectors_attachments_and_names() {
        let vectors = vectors();
        for case in vectors["attachments"].as_array().unwrap() {
            let binary = case["binary"].as_str().unwrap();
            assert_eq!(
                apparmor_attachment(binary).as_deref(),
                case["attachment"].as_str(),
                "{binary}"
            );
        }
        for case in vectors["names"].as_array().unwrap() {
            let attachment = case["attachment"].as_str().unwrap();
            assert_eq!(
                apparmor_profile_name(attachment),
                case["name"].as_str().unwrap()
            );
        }
    }
}
