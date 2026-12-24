//! The process-group sweep of docs/design/runtimes.md §6.3.
//!
//! The driver starts each `bash` command in a process group of its own and
//! appends to the chat's pid file ([`super::spawn::pid_file`], passed as
//! `CYPHER_CLAUDE_PID_FILE`):
//!
//! ```text
//! {"op":"spawn","pgid":N,"pid":N,"startMs":<epoch ms>,"toolUseId":"…","chatId":"…"}
//! {"op":"exit","pgid":N}
//! ```
//!
//! When the driver exits (any cause) and at engine boot, Rust kills every
//! group that was spawned and never recorded as exited, with SIGTERM to
//! `-pgid`, then SIGKILL after a grace, and then empties the file. A group
//! counts as the driver's while its leader still runs and started within
//! [`START_SLACK`] of `startMs` (a reused pid has another start time), and
//! also once its leader is gone while the group still has members: those are
//! the call's background jobs (`cmd &` survives the call, as on Pi, §6.3),
//! and no process can be given the group's id while the group exists.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

/// How far a leader's start time may be from the recorded `startMs` and
/// still count as the same process.
pub const START_SLACK: Duration = Duration::from_secs(3);

/// One group the sweep killed (the `reaped` frame's shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReapedGroup {
    pub pgid: i32,
    pub tool_use_id: Option<String>,
    pub signal: &'static str,
}

#[derive(Debug, Clone)]
struct Recorded {
    pid: i32,
    start_ms: u64,
    tool_use_id: Option<String>,
}

/// The groups a pid file says were spawned and never exited, by pgid.
fn open_groups(text: &str) -> BTreeMap<i32, Recorded> {
    let mut open = BTreeMap::new();
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(pgid) = value
            .get("pgid")
            .and_then(Value::as_i64)
            .and_then(|n| i32::try_from(n).ok())
            .filter(|n| *n > 1)
        else {
            continue;
        };
        match value.get("op").and_then(Value::as_str) {
            Some("spawn") => {
                let pid = value
                    .get("pid")
                    .and_then(Value::as_i64)
                    .and_then(|n| i32::try_from(n).ok())
                    .unwrap_or(pgid);
                open.insert(
                    pgid,
                    Recorded {
                        pid,
                        start_ms: value.get("startMs").and_then(Value::as_u64).unwrap_or(0),
                        tool_use_id: value
                            .get("toolUseId")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    },
                );
            }
            Some("exit") => {
                open.remove(&pgid);
            }
            _ => {}
        }
    }
    open
}

/// The start time of a running process, epoch ms; `None` when it is gone.
#[cfg(target_os = "macos")]
fn process_start_ms(pid: i32) -> Option<u64> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // A zombie still answers; it has nothing left to kill.
    if info.pbi_status == libc::SZOMB {
        return None;
    }
    Some(info.pbi_start_tvsec * 1000 + info.pbi_start_tvusec / 1000)
}

#[cfg(target_os = "linux")]
fn process_start_ms(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the parenthesised command name; state is field 3,
    // starttime field 22 (clock ticks since boot).
    let rest = &stat[stat.rfind(')')? + 2..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if fields.first() == Some(&"Z") {
        return None;
    }
    let ticks: u64 = fields.get(19)?.parse().ok()?;
    // SAFETY: sysconf has no preconditions.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let hz = u64::try_from(hz).ok().filter(|hz| *hz > 0)?;
    let boot: u64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    Some(boot * 1000 + ticks * 1000 / hz)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_start_ms(_pid: i32) -> Option<u64> {
    None
}

/// Whether the recorded leader is still the process the driver started.
fn same_process(recorded: &Recorded) -> bool {
    let Some(started) = process_start_ms(recorded.pid) else {
        return false;
    };
    started.abs_diff(recorded.start_ms) <= START_SLACK.as_millis() as u64
}

#[cfg(unix)]
fn signal_group(pgid: i32, signal: libc::c_int) -> bool {
    // SAFETY: kill(2) on a negative pid signals that process group.
    unsafe { libc::kill(-pgid, signal) == 0 }
}

#[cfg(unix)]
fn group_alive(pgid: i32) -> bool {
    signal_group(pgid, 0)
}

/// Whether the sweep may kill a recorded group, and whether its leader is
/// still the recorded process: the leader runs with its start time, or it is
/// gone (no process, or a zombie) and the group lives on in its background
/// jobs. A leader pid now held by another process means the group is gone
/// and the pid reused.
#[cfg(unix)]
fn ours(pgid: i32, recorded: &Recorded) -> Option<bool> {
    match process_start_ms(recorded.pid) {
        Some(started) => {
            (started.abs_diff(recorded.start_ms) <= START_SLACK.as_millis() as u64).then_some(true)
        }
        None => group_alive(pgid).then_some(false),
    }
}

/// Whether `path` (a chat's `pids.jsonl`) currently records at least one live
/// process group belonging to this chat (an active shell call or a detached
/// `cmd &` background job whose group still has live members). Read-only:
/// never signals or modifies the file.
#[cfg(unix)]
pub fn has_live_groups(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    open_groups(&text)
        .into_iter()
        .any(|(pgid, recorded)| ours(pgid, &recorded).is_some())
}

#[cfg(not(unix))]
pub fn has_live_groups(_path: &Path) -> bool {
    false
}

/// Sweep one pid file: kill the live groups it recorded, then empty it.
/// Blocking (it waits up to `grace` for SIGTERM to work); call from a
/// blocking context.
#[cfg(unix)]
pub fn sweep_file(path: &Path, grace: Duration) -> Vec<ReapedGroup> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let targets: Vec<(i32, Recorded, bool)> = open_groups(&text)
        .into_iter()
        .filter_map(|(pgid, recorded)| ours(pgid, &recorded).map(|leader| (pgid, recorded, leader)))
        .collect();
    // A running leader is signalled as well as the group: a group whose
    // leader has not entered it yet (setpgid racing the record) does not
    // exist under that id. A gone leader's pid is never signalled.
    let signal = |pgid: i32, recorded: &Recorded, leader: bool, signal: libc::c_int| {
        signal_group(pgid, signal);
        if leader {
            // SAFETY: kill(2) on the recorded leader, its start time checked.
            unsafe { libc::kill(recorded.pid, signal) };
        }
    };
    let mut reaped = Vec::new();
    for (pgid, recorded, leader) in &targets {
        signal(*pgid, recorded, *leader, libc::SIGTERM);
        reaped.push(ReapedGroup {
            pgid: *pgid,
            tool_use_id: recorded.tool_use_id.clone(),
            signal: "SIGTERM",
        });
    }
    let alive = |pgid: i32, recorded: &Recorded, leader: bool| {
        group_alive(pgid) || (leader && same_process(recorded))
    };
    let deadline = std::time::Instant::now() + grace;
    while targets
        .iter()
        .any(|(pgid, recorded, leader)| alive(*pgid, recorded, *leader))
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    for (group, (pgid, recorded, leader)) in reaped.iter_mut().zip(&targets) {
        if alive(*pgid, recorded, *leader) {
            signal(*pgid, recorded, *leader, libc::SIGKILL);
            group.signal = "SIGKILL";
        }
    }
    // Every recorded group is dealt with: start the next driver on an empty
    // file (a file that cannot be emptied is left; the next sweep re-checks
    // each entry's start time anyway).
    let _ = std::fs::write(path, "");
    for group in &reaped {
        tracing::info!(
            pgid = group.pgid,
            tool = group.tool_use_id.as_deref().unwrap_or(""),
            signal = group.signal,
            "reaped a Claude runtime process group"
        );
    }
    reaped
}

#[cfg(not(unix))]
pub fn sweep_file(_path: &Path, _grace: Duration) -> Vec<ReapedGroup> {
    Vec::new()
}

/// Engine boot: sweep every chat's pid file under `state_dir`. A driver
/// cannot outlive the engine that spawned it by design (kill_on_drop, own
/// group), but its `bash` groups can (surprise 5).
pub fn sweep_all(state_dir: &Path, grace: Duration) -> Vec<ReapedGroup> {
    let Ok(chats) = std::fs::read_dir(state_dir.join("claude-runtime")) else {
        return Vec::new();
    };
    chats
        .flatten()
        .map(|entry| entry.path().join("pids.jsonl"))
        .filter(|path| path.is_file())
        .flat_map(|path| sweep_file(&path, grace))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exits_close_groups_and_junk_is_skipped() {
        let text = concat!(
            "{\"op\":\"spawn\",\"pgid\":10,\"pid\":10,\"startMs\":5,\"toolUseId\":\"a\"}\n",
            "not json\n",
            "{\"op\":\"spawn\",\"pgid\":11,\"pid\":11,\"startMs\":6}\n",
            "{\"op\":\"exit\",\"pgid\":10}\n",
            "{\"op\":\"spawn\",\"pgid\":1,\"pid\":1,\"startMs\":6}\n",
        );
        let open = open_groups(text);
        assert_eq!(open.keys().copied().collect::<Vec<_>>(), vec![11]);
    }

    /// A call's leader exited and left `sleep 30 &` in its group (it
    /// survives the call, §6.3): the sweep still kills the group.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_gone_leaders_background_job_is_swept() {
        use std::os::unix::process::CommandExt;
        // A fresh directory, removed even when an assertion fails.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let pids = dir.join("pids.jsonl");
        let marker = dir.join("bg.pid");
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let mut leader = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("sleep 30 & echo $! > {}", marker.display()))
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = leader.id() as i32;
        leader.wait().unwrap();
        let background: i32 = std::fs::read_to_string(&marker)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(group_alive(pgid), "the background sleep keeps the group");
        std::fs::write(
            &pids,
            format!("{{\"op\":\"spawn\",\"pgid\":{pgid},\"pid\":{pgid},\"startMs\":{started},\"toolUseId\":\"t\"}}\n"),
        )
        .unwrap();
        assert!(
            has_live_groups(&pids),
            "live detached background job must be detected without mutating pids.jsonl"
        );
        let reaped = sweep_file(&pids, Duration::from_secs(2));
        assert_eq!(reaped.len(), 1);
        assert_eq!(reaped[0].pgid, pgid);
        // The sleep was its parent's; once killed it is reaped by init.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while group_alive(pgid) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!group_alive(pgid));
        assert!(!has_live_groups(&pids));
        // SAFETY: probing a pid with signal 0.
        assert_ne!(unsafe { libc::kill(background, 0) }, 0);
        assert_eq!(std::fs::read_to_string(&pids).unwrap(), "");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn own_start_time_is_read_and_a_wrong_one_is_not_ours() {
        let me = std::process::id() as i32;
        let started = process_start_ms(me).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        assert!(started <= now + 1000);
        let mine = Recorded {
            pid: me,
            start_ms: started,
            tool_use_id: None,
        };
        assert!(same_process(&mine));
        let reused = Recorded {
            start_ms: started.saturating_sub(60_000),
            ..mine
        };
        assert!(!same_process(&reused));
    }
}
