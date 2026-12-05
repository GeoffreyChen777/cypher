//! `cypher e2e`: Settings → Encryption for a device without the desktop UI
//! (docs/design/e2e-chats.md §11), such as a headless Linux engine. Every
//! call goes to this device's own engine over IPC. Passphrases are read from
//! the terminal without echo, or as one line on stdin when it isn't a
//! terminal (`printf '%s\n' "$PASS" | cypher e2e unlock`).

use std::io::{BufRead, IsTerminal, Write};
use std::time::Duration;

use anyhow::{Context, bail};
use cypher_engine::{EngineConfig, WorkspaceScope};
use cypher_proto::{DeviceKeyState, DeviceKeyStatus, EncryptionState};
use cypher_rpc::{RpcClient, RpcError, methods};

#[derive(clap::Subcommand)]
pub enum E2eCommand {
    /// Show whether this device holds the key and which devices can read
    /// encrypted chats (the default without a subcommand).
    Status,
    /// Turn on encryption and set the recovery passphrase.
    Setup {
        /// Use a suggested passphrase (printed once) instead of typing one.
        #[arg(long)]
        suggest: bool,
    },
    /// Open the keys on this device with the recovery passphrase.
    Unlock,
    /// Set a new recovery passphrase.
    ChangePassphrase {
        #[arg(long)]
        suggest: bool,
    },
    /// Give a receive-only device the key, so it reads encrypted chats.
    Allow {
        /// Its device id (`cypher e2e status` lists them).
        device: String,
    },
    /// Mint a new key for new messages.
    Rotate,
    /// Encrypt new chats by default (`on`) or not (`off`).
    NewChats {
        #[arg(value_parser = ["on", "off"])]
        value: String,
    },
}

pub async fn run(config: EngineConfig, command: Option<E2eCommand>) -> anyhow::Result<()> {
    let Some(live) = crate::setup_cli::connect(&config).await? else {
        bail!("Cypher isn't running on this device. Run `cypher setup`, then try again.");
    };
    if live.scope == WorkspaceScope::Local {
        bail!(
            "Encryption needs this device connected to your Cypher account. Run `cypher setup` to connect it."
        );
    }
    let client = &live.client;
    let state = match command.unwrap_or(E2eCommand::Status) {
        E2eCommand::Status => settled(client).await?,
        E2eCommand::Setup { suggest } => {
            let passphrase = new_passphrase(suggest)?;
            println!("Turning on encryption… (deriving the recovery key takes a moment)");
            let state = call(client, methods::SET_UP_ENCRYPTION, &passphrase).await?;
            println!("✓ Encryption is on.");
            state
        }
        E2eCommand::Unlock => {
            let passphrase = read_secret("Recovery passphrase: ")?;
            let state = call(client, methods::UNLOCK_ENCRYPTION, &passphrase).await?;
            println!("✓ This device holds the key.");
            state
        }
        E2eCommand::ChangePassphrase { suggest } => {
            let passphrase = new_passphrase(suggest)?;
            let state = call(client, methods::CHANGE_RECOVERY_PASSPHRASE, &passphrase).await?;
            println!("✓ Recovery passphrase saved.");
            state
        }
        E2eCommand::Allow { device } => {
            let state = request(
                client,
                methods::ALLOW_DEVICE_KEY,
                serde_json::json!({ "deviceId": device }),
            )
            .await?;
            println!("✓ {device} can read encrypted chats.");
            state
        }
        E2eCommand::Rotate => {
            let state = request(client, methods::ROTATE_KEYS, serde_json::json!({})).await?;
            println!("✓ Keys rotated. New messages use the new key.");
            state
        }
        E2eCommand::NewChats { value } => {
            request(
                client,
                methods::SET_NEW_CHATS_ENCRYPTED,
                serde_json::json!({ "encrypted": value == "on" }),
            )
            .await?
        }
    };
    print!("{}", status_text(&state));
    Ok(())
}

/// The state once the engine has read the key records (or after a short
/// wait, as it stands).
async fn settled(client: &RpcClient) -> anyhow::Result<EncryptionState> {
    let mut rx = client
        .subscribe(methods::WATCH_ENCRYPTION_STATE, serde_json::json!({}))
        .await
        .map_err(engine_error)?;
    let mut last = None;
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(value) = rx.recv().await {
            if let Ok(state) = serde_json::from_value::<EncryptionState>(value) {
                let synced = state.synced;
                last = Some(state);
                if synced {
                    return;
                }
            }
        }
    })
    .await;
    last.context("The engine didn't report its encryption state. Check `cypher logs`.")
}

async fn call(
    client: &RpcClient,
    method: &str,
    passphrase: &str,
) -> anyhow::Result<EncryptionState> {
    request(
        client,
        method,
        serde_json::json!({ "passphrase": passphrase }),
    )
    .await
}

async fn request(
    client: &RpcClient,
    method: &str,
    params: serde_json::Value,
) -> anyhow::Result<EncryptionState> {
    let value = client.call(method, params).await.map_err(engine_error)?;
    serde_json::from_value(value).context("The engine's encryption reply was unreadable.")
}

fn engine_error(err: RpcError) -> anyhow::Error {
    match err {
        // The engine's own message is written for people.
        RpcError::Failed(message) => anyhow::anyhow!(printable(&message)),
        other => anyhow::anyhow!("The engine didn't answer: {other}"),
    }
}

fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// A new passphrase: suggested, or typed twice (once from a pipe).
fn new_passphrase(suggest: bool) -> anyhow::Result<String> {
    if suggest {
        let phrase = cypher_e2e::recovery::suggest();
        println!(
            "Your recovery passphrase (write it down; it isn't shown again):\n\n    {phrase}\n"
        );
        return Ok(phrase);
    }
    println!(
        "If every device you use is lost, the recovery passphrase is the only way back to your encrypted chats. Use at least 12 characters."
    );
    let first = read_secret("New recovery passphrase: ")?;
    if !std::io::stdin().is_terminal() {
        return Ok(first);
    }
    let second = read_secret("Repeat it: ")?;
    if first != second {
        bail!("The two passphrases don't match. Nothing was changed.");
    }
    Ok(first)
}

/// Read a secret line: without echo on a terminal, else one line of stdin.
fn read_secret(prompt: &str) -> anyhow::Result<String> {
    let stdin = std::io::stdin();
    let mut line = String::new();
    if !stdin.is_terminal() {
        stdin
            .lock()
            .read_line(&mut line)
            .context("Couldn't read the passphrase from stdin.")?;
        return Ok(trim_line(line));
    }
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let _echo = EchoOff::new();
    let read = stdin.lock().read_line(&mut line);
    drop(_echo);
    eprintln!();
    read.context("Couldn't read the passphrase.")?;
    Ok(trim_line(line))
}

fn trim_line(mut line: String) -> String {
    while line.ends_with(['\n', '\r']) {
        line.pop();
    }
    line
}

/// The terminal's echo, off until dropped.
struct EchoOff(Option<libc::termios>);

impl EchoOff {
    fn new() -> Self {
        // SAFETY: tcgetattr/tcsetattr on stdin with a zeroed, then filled,
        // termios owned by this frame.
        unsafe {
            let mut term: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut term) != 0 {
                return Self(None);
            }
            let saved = term;
            term.c_lflag &= !libc::ECHO;
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &term) != 0 {
                return Self(None);
            }
            Self(Some(saved))
        }
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        if let Some(saved) = self.0 {
            // SAFETY: restores the attributes read in `new`.
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &saved);
            }
        }
    }
}

/// One device's line. Pure.
fn device_line(device: &DeviceKeyStatus) -> String {
    // The chain names its members; others go by their id alone.
    let name = match device.name.as_deref().filter(|n| !n.trim().is_empty()) {
        Some(name) => format!("{} ({})", printable(name), device.device_id),
        None => device.device_id.clone(),
    };
    let standing = match device.state {
        DeviceKeyState::CanRead => "reads encrypted chats",
        DeviceKeyState::WaitingForKey => "waiting for the key",
        DeviceKeyState::ReceiveOnly => {
            "receive-only, can't read encrypted chats (`cypher e2e allow <id>`)"
        }
        DeviceKeyState::OlderCypher => "runs an older Cypher, can't read encrypted chats",
        DeviceKeyState::NotInGroup => "not in your device group",
    };
    let mut line = format!("  {name}: {standing}");
    if device.is_self {
        line.push_str(" · this device");
    }
    if device.blocks_default {
        line.push_str(" · keeps new chats from being encrypted by default");
    }
    line
}

/// `cypher e2e status`. Pure.
fn status_text(state: &EncryptionState) -> String {
    let mut out = String::new();
    let line = match (state.published_version > 0, state.key_held) {
        (_, true) => "Encryption: on · this device holds the key".to_string(),
        (true, false) => {
            "Encryption: on · this device doesn't have the key yet (`cypher e2e unlock`)".into()
        }
        (false, _) if state.switch == "off" => {
            "Encryption: not available on this server yet".into()
        }
        (false, _) => "Encryption: off (`cypher e2e setup`)".into(),
    };
    out.push_str(&line);
    out.push('\n');
    if let Some(version) = state.key_version {
        out.push_str(&format!("Key version: {version}\n"));
    }
    // Only a member can check the recovery and policy records.
    if state.published_version > 0 && state.member {
        out.push_str(&format!(
            "Recovery passphrase: {}\n",
            if state.recovery_set { "set" } else { "not set" }
        ));
        let default = match state.policy.as_ref().map(|p| p.new_chats.as_str()) {
            Some("encrypted") => "encrypted",
            _ => "plaintext",
        };
        out.push_str(&format!("New chats: {default}\n"));
    }
    if let Some(error) = &state.error {
        out.push_str(&format!("Last sync: {}\n", printable(error)));
    }
    if !state.devices.is_empty() {
        out.push_str("Devices:\n");
        for device in &state.devices {
            out.push_str(&device_line(device));
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, state: DeviceKeyState) -> DeviceKeyStatus {
        DeviceKeyStatus {
            device_id: id.into(),
            name: Some(format!("{id} name")),
            state,
            seen_at: None,
            blocks_default: false,
            is_self: false,
        }
    }

    #[test]
    fn status_names_the_next_step_for_each_stage() {
        let mut state = EncryptionState {
            switch: "off".into(),
            member: true,
            ..Default::default()
        };
        assert!(status_text(&state).starts_with("Encryption: not available"));
        state.switch = "manual".into();
        assert!(status_text(&state).contains("`cypher e2e setup`"));
        state.published_version = 1;
        assert!(status_text(&state).contains("`cypher e2e unlock`"));
        state.key_held = true;
        state.key_version = Some(1);
        state.recovery_set = true;
        let text = status_text(&state);
        assert!(text.starts_with("Encryption: on · this device holds the key\n"));
        assert!(text.contains("Key version: 1\nRecovery passphrase: set\nNew chats: plaintext\n"));
    }

    #[test]
    fn each_device_says_where_it_stands() {
        let mut state = EncryptionState {
            switch: "manual".into(),
            published_version: 1,
            key_held: true,
            ..Default::default()
        };
        state.devices = vec![
            DeviceKeyStatus {
                is_self: true,
                ..device("mac", DeviceKeyState::CanRead)
            },
            device("vps", DeviceKeyState::ReceiveOnly),
            DeviceKeyStatus {
                name: None,
                blocks_default: true,
                ..device("ios-1", DeviceKeyState::OlderCypher)
            },
        ];
        let text = status_text(&state);
        assert!(text.contains("  mac name (mac): reads encrypted chats · this device\n"));
        assert!(text.contains("`cypher e2e allow <id>`"));
        assert!(text.contains(
            "  ios-1: runs an older Cypher, can't read encrypted chats · keeps new chats from being encrypted by default\n"
        ));
        // Outside the group the records can't be checked: no claims.
        state.member = false;
        assert!(!status_text(&state).contains("Recovery passphrase"));
    }

    #[test]
    fn a_piped_line_loses_only_its_line_ending() {
        assert_eq!(trim_line("  pass phrase  \r\n".into()), "  pass phrase  ");
    }
}
