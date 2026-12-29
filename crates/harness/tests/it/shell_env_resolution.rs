//! End-to-end: a CLI visible only through the login shell's PATH resolves.
//!
//! Spawns a fresh child of the current test binary with a controlled
//! `SHELL`/`HOME`/`PATH` so parallel sibling tests in the shared integration
//! binary never observe a mutated environment or login-shell snapshot cache.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use cypher_harness::pi::PiHarness;

const CHILD_SHELL_BIN_ENV: &str = "CYPHER_TEST_SHELL_ENV_BIN";

fn write_executable(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn cli_on_login_shell_path_only_is_resolved() {
    if let Some(shell_bin) = std::env::var_os(CHILD_SHELL_BIN_ENV) {
        let shell_bin = PathBuf::from(shell_bin);
        let home = PathBuf::from(std::env::var_os("HOME").expect("child HOME"));
        let snapshot = cypher_harness::shell_env::login_shell_path().expect("snapshot captured");
        let snapshot = snapshot.to_string_lossy();
        assert!(
            snapshot.starts_with(&format!("{}:", shell_bin.display())),
            "snapshot should carry the shell-shaped PATH, got: {snapshot}"
        );

        // The CLI is only reachable through the snapshot, proving resolution
        // consulted the login-shell PATH.
        let helper = cypher_harness::resolve_cli("helper-cli")
            .expect("helper-cli resolves via login-shell PATH");
        assert_eq!(helper, shell_bin.join("helper-cli"), "{helper:?}");
        // The native pi harness resolves the pi CLI itself.
        let pi = PiHarness::new(home.join("agent-sessions"))
            .launch_program()
            .expect("pi resolves via login-shell PATH");
        assert_eq!(pi, shell_bin.join("pi"), "{pi:?}");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let shell_bin = dir.path().join("shell-bin");
    std::fs::create_dir(&shell_bin).unwrap();
    write_executable(&shell_bin.join("helper-cli"), "#!/bin/sh\nexit 0\n");
    write_executable(&shell_bin.join("pi"), "#!/bin/sh\nexit 0\n");

    // A $SHELL whose init shapes PATH — the shape resolution must survive.
    let fake_shell = dir.path().join("fake-shell");
    write_executable(
        &fake_shell,
        &format!(
            "#!/bin/sh\nPATH=\"{}:/usr/bin:/bin\"; export PATH\n\
             while [ \"$#\" -gt 0 ]; do\n\
               if [ \"$1\" = \"-c\" ]; then shift; exec /bin/sh -c \"$1\"; fi\n\
               shift\n\
             done\nexit 1\n",
            shell_bin.display()
        ),
    );

    // A GUI/service-launch environment: minimal PATH, no CLIs reachable, HOME
    // pointed away from any real install dirs — isolated in a child process.
    let exe = std::env::current_exe().expect("current test binary");
    let out = std::process::Command::new(exe)
        .env("SHELL", &fake_shell)
        .env("HOME", dir.path())
        .env("PATH", "/usr/bin:/bin")
        .env(CHILD_SHELL_BIN_ENV, &shell_bin)
        .env_remove("PI_EXECUTABLE")
        .env_remove("CYPHER_NO_LOGIN_SHELL")
        .args([
            "--exact",
            "shell_env_resolution::cli_on_login_shell_path_only_is_resolved",
            "--nocapture",
        ])
        .output()
        .expect("spawn child test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "login-shell resolution child failed:\nstdout={stdout}\nstderr={}",
        String::from_utf8_lossy(&out.stderr),
    );
}
