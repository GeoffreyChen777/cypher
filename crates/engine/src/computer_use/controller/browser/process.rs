//! One child, two anonymous pipes. No websocket listener, DevToolsActivePort
//! discovery, inherited environment, shell, profile reuse, or target discovery.
use std::io::{PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use cypher_desktop_control::CancellationToken;
use serde_json::Value;
use tempfile::TempDir;

use super::{Result, error};

const MISSING: &str = "Requires a current Google-signed Google Chrome in Applications. No browser was installed or opened.";
const CLOSED: &str = "Private Chrome pipe closed or malformed. Outcome unknown; do not replay.";
const STOPPED: &str = "Chrome interaction cancelled. Do not replay.";

pub(super) fn executable() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(path) = super::tests::FIXTURE_CHROME.get() {
        return Ok(path.clone());
    }
    let app = Path::new("/Applications/Google Chrome.app");
    let exe = app.join("Contents/MacOS/Google Chrome");
    if !exe.is_file() || exe.canonicalize().ok().as_ref() != Some(&exe) {
        return Err(error(MISSING));
    }
    let status = Command::new("/usr/bin/codesign")
        .env_clear()
        .args(["--verify", "--deep", "--strict", "-R",
            r#"anchor apple generic and identifier "com.google.Chrome" and certificate leaf[subject.OU] = "EQHXZ8M8AV""#])
        .arg(app)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .status().map_err(|_| error(MISSING))?;
    if !status.success() {
        return Err(error(MISSING));
    }
    Ok(exe)
}

fn duplicate(fd: &impl AsRawFd) -> std::io::Result<OwnedFd> {
    // Keep both sources out of the destination range even if 3 or 4 was free.
    // SAFETY: F_DUPFD_CLOEXEC creates a new, exclusively owned descriptor.
    let copy = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 5) };
    if copy < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
}

fn nonblocking(fd: &impl AsRawFd) -> std::io::Result<()> {
    // SAFETY: parent pipe end only; FD remains borrowed throughout.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub(super) struct Pipe {
    child: Child,
    profile: TempDir,
    tx: PipeWriter,
    rx: PipeReader,
    buf: Vec<u8>,
    cancel: CancellationToken,
    deadline: Instant,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // The unreaped direct child pins the process group ID. Never look up
        // processes by name or signal an unrelated instance.
        // SAFETY: spawned with process_group(0), never waited elsewhere.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        // TempDir removes only our private profile, after process termination.
    }
}

impl Pipe {
    pub(super) fn launch(exe: &Path, cancel: CancellationToken) -> Result<Self> {
        let fail = |_| error("Could not start confined headless Chrome with private pipes.");
        let profile = tempfile::Builder::new()
            .prefix("cu-page-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .map_err(fail)?;
        let home = profile.path();
        let (input, tx) = std::io::pipe().map_err(fail)?;
        let (rx, output) = std::io::pipe().map_err(fail)?;
        nonblocking(&tx).map_err(fail)?;
        nonblocking(&rx).map_err(fail)?;
        let reader = duplicate(&input).map_err(fail)?;
        let writer = duplicate(&output).map_err(fail)?;
        // A second Seatbelt wrapper prevents Chrome's individual services
        // from entering their own sandboxes on macOS. Keep Chrome sandboxed.
        // No DIRECT proxy fallback, including Chrome's implicit loopback
        // bypass. The proxy itself cannot resolve; see also Fetch and CSP.
        let mut cmd = Command::new(exe);
        cmd.env_clear()
            .env("HOME", home)
            .env("CFFIXED_USER_HOME", home)
            .env("TMPDIR", home)
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .arg(format!(
                "--user-data-dir={}",
                home.join("profile").display()
            ))
            .args([
                "--headless=new",
                "--remote-debugging-pipe",
                "--no-startup-window",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--disable-background-networking",
                "--disable-component-update",
                "--disable-sync",
                "--disable-default-apps",
                "--disable-breakpad",
                "--disable-crash-reporter",
                "--use-mock-keychain",
                "--password-store=basic",
                "--disable-notifications",
                "--disable-print-preview",
                "--mute-audio",
                "--disable-features=MediaRouter,OptimizationHints,AutofillServerCommunication",
                "--proxy-server=http://blocked.invalid:9",
                "--proxy-bypass-list=<-loopback>",
                "--host-resolver-rules=MAP * ~NOTFOUND",
                "--disable-quic",
                "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
            ]);
        // SAFETY: only async-signal-safe dup2 runs between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                if libc::dup2(reader.as_raw_fd(), 3) < 0 || libc::dup2(writer.as_raw_fd(), 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        if cancel.is_cancelled() {
            return Err(error(STOPPED));
        }
        let child = cmd.spawn().map_err(fail)?;
        let pipe = Self {
            child,
            profile,
            tx,
            rx,
            cancel,
            buf: Vec::new(),
            deadline: Instant::now() + Duration::from_secs(12),
        };
        #[cfg(test)]
        if super::tests::FIXTURE_CHROME.get().is_some_and(|p| p == exe) {
            assert!(!cypher_desktop_control::is_google_chrome(pipe.child.id()));
            return Ok(pipe);
        }
        if !cypher_desktop_control::is_google_chrome(pipe.child.id()) {
            return Err(error(
                "Chrome process signature mismatch. Isolated page closed.",
            ));
        }
        Ok(pipe)
    }

    pub(super) fn begin(&mut self) {
        self.deadline = Instant::now() + Duration::from_secs(10);
    }

    pub(super) fn wait(&self, ms: u64) -> Result<()> {
        if self.cancel.wait_timeout(Duration::from_millis(ms)) {
            return Err(error(STOPPED));
        }
        if Instant::now() >= self.deadline {
            return Err(error("Chrome timed out. Outcome unknown; do not replay."));
        }
        Ok(())
    }

    pub(super) fn send(&mut self, msg: &Value) -> Result<()> {
        let mut frame = serde_json::to_vec(msg).map_err(|_| error(CLOSED))?;
        frame.push(0);
        let mut bytes = frame.as_slice();
        while !bytes.is_empty() {
            self.wait(0)?;
            let mut written = Ok(0);
            // Same admission barrier as native events. Never hold it while
            // blocked on a full pipe or waiting for a browser acknowledgement.
            if !self.cancel.deliver(|| written = self.tx.write(bytes)) {
                return Err(error(STOPPED));
            }
            match written {
                Ok(0) => return Err(error(CLOSED)),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => self.wait(2)?,
                Err(_) => return Err(error(CLOSED)),
            }
        }
        Ok(())
    }

    pub(super) fn recv(&mut self) -> Result<Value> {
        let mut start = 0;
        loop {
            self.wait(0)?;
            if let Some(pos) = self.buf[start..].iter().position(|&b| b == 0) {
                let end = start + pos;
                let msg = serde_json::from_slice(&self.buf[..end]).map_err(|_| error(CLOSED))?;
                self.buf.drain(..=end);
                return Ok(msg);
            }
            start = self.buf.len();
            if start > 4 * 1024 * 1024 {
                return Err(error(CLOSED));
            }
            let mut bytes = [0; 16384];
            match self.rx.read(&mut bytes) {
                Ok(0) => return Err(error(CLOSED)),
                Ok(n) => self.buf.extend_from_slice(&bytes[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => self.wait(2)?,
                Err(_) => return Err(error(CLOSED)),
            }
        }
    }

    pub(super) fn check(&self) -> Result<()> {
        if self
            .profile
            .path()
            .join("profile/DevToolsActivePort")
            .exists()
        {
            return Err(error("Unexpected debugging port; Chrome closed."));
        }
        self.wait(0)
    }

    #[cfg(test)]
    pub(super) fn identity(&self) -> (u32, PathBuf) {
        (self.child.id(), self.profile.path().to_owned())
    }

    #[cfg(test)]
    pub(super) fn simulate_wedged_child(&mut self) {
        // SAFETY: only the owned child; Drop will SIGKILL and reap even if stopped.
        assert_eq!(
            unsafe { libc::kill(self.child.id() as i32, libc::SIGSTOP) },
            0
        );
    }

    #[cfg(test)]
    pub(super) fn simulate_exit(&mut self) {
        self.child.kill().unwrap();
    }
}
