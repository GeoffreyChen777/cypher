//! The support files every Pi (and Claude driver) Cypher launches loads by
//! path: the engine client module the bundled extensions import
//! (`CYPHER_ENGINE_CLIENT_MODULE`), the app's own extensions (`--extension`)
//! and the bot tools (`-e`). They are compiled into this binary and written
//! out for the runtimes to read.
//!
//! They must exist at *every* launch, not only the first. They used to be
//! written once per engine process into a fresh `$TMPDIR` folder
//! (`cypher-private-support-XXXXXX`), but macOS's `dirhelper` deletes files
//! in `$TMPDIR` untouched for three days (daily at 03:35), under a live
//! engine: every Pi launched after that (a resumed chat, a memory pass)
//! died with "Failed to load extension …: Extension path does not exist"
//! until the app restarted.
//!
//! So the engine names a stable folder under its data directory
//! (`<data>/pi-runtime/support`, `PiHarness::with_support_dir`), and
//! [`dir`] checks every file against the copy in this binary right before
//! each launch, rewriting (atomically) any that is missing or different.
//! Without a configured folder (tests, a system Pi) a private temp folder
//! serves, checked the same way.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The engine client module the extensions import.
pub(crate) const ENGINE_CLIENT: &str = "engine-client.mjs";
/// The bot tools extension.
pub(crate) const BOT_TOOLS: &str = "cypher-bot-tools.ts";
/// What the chat renders (`chat-rendering.ts`), loaded into every Pi.
pub(crate) const CHAT_RENDERING: &str = "cypher-chat-rendering.ts";
/// The `/explain` command and its live session explainer (`explain.ts`).
pub(crate) const EXPLAIN: &str = "cypher-explain.ts";
/// The memory tools (`memory.ts`), loaded into every run.
pub(crate) const MEMORY: &str = "cypher-memory.ts";
/// The Computer Use v1 desktop tools (`desktop-tools.ts`), loaded ONLY into
/// normal local interactive macOS desktop runs when Computer Use is active.
pub(crate) const DESKTOP_TOOLS: &str = "cypher-desktop-tools.ts";

/// Every support file, by name, with the contents this binary ships.
pub(crate) const FILES: [(&str, &str); 6] = [
    (ENGINE_CLIENT, include_str!("engine-client.mjs")),
    (BOT_TOOLS, include_str!("bot-tools.ts")),
    (CHAT_RENDERING, include_str!("chat-rendering.ts")),
    (EXPLAIN, include_str!("explain.ts")),
    (MEMORY, include_str!("memory.ts")),
    (DESKTOP_TOOLS, include_str!("desktop-tools.ts")),
];

/// The folder holding every support file as this binary ships it, checked
/// (and restored where needed) now: `configured` when the engine named one,
/// else this process's private temp folder.
pub(crate) fn dir(configured: Option<&Path>) -> io::Result<PathBuf> {
    let dir = match configured {
        Some(dir) => dir.to_path_buf(),
        None => fallback()?,
    };
    ensure(&dir)?;
    Ok(dir)
}

/// This process's temp folder for the support files, named once.
fn fallback() -> io::Result<PathBuf> {
    static DIRECTORY: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
    DIRECTORY
        .get_or_init(|| {
            tempfile::Builder::new()
                .prefix("cypher-private-support-")
                .tempdir()
                .map(tempfile::TempDir::keep)
                .map_err(|e| e.to_string())
        })
        .clone()
        .map_err(io::Error::other)
}

/// Make `dir` hold every support file exactly as this binary ships it:
/// the folder private to this user (created when missing), each file
/// missing or different rewritten whole. Cheap when nothing changed (a
/// read of ~60 KB).
pub(crate) fn ensure(dir: &Path) -> io::Result<()> {
    private_dir(dir)?;
    let mut written = Vec::new();
    for (name, contents) in FILES {
        let path = dir.join(name);
        if std::fs::read(&path).is_ok_and(|bytes| bytes == contents.as_bytes()) {
            continue;
        }
        write_whole(dir, name, contents)?;
        written.push(name);
    }
    if !written.is_empty() {
        tracing::info!(dir = %dir.display(), files = ?written, "wrote the runtime support files");
    }
    Ok(())
}

/// `dir`, created when missing, as a real folder owned by this user and
/// closed to others (Pi runs the code in it).
fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a folder", dir.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: geteuid has no preconditions and cannot fail.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} belongs to another user", dir.display()),
            ));
        }
        if meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Write `name` in `dir` whole or not at all: a private temporary file
/// renamed over it, so a runtime starting meanwhile reads the old or the
/// new file, never half of one.
fn write_whole(dir: &Path, name: &str, contents: &str) -> io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temporary = dir.join(format!(".{name}.{}.{n}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options
        .open(&temporary)
        .and_then(|mut file| file.write_all(contents.as_bytes()))
        .and_then(|()| std::fs::rename(&temporary, dir.join(name)));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(dir: &Path, name: &str) -> String {
        std::fs::read_to_string(dir.join(name)).unwrap()
    }

    /// The owner's 2026-11-30 failure: the files vanished from under a live
    /// engine (macOS's `dirhelper` emptied the temp folder). The next
    /// launch's check writes them again; so does one whose whole folder is
    /// gone, and one whose file is stale (another build's).
    #[test]
    fn every_launch_finds_the_files_even_after_they_were_deleted() {
        let root = tempfile::tempdir().unwrap();
        let support = root.path().join("pi-runtime").join("support");
        assert_eq!(dir(Some(&support)).unwrap(), support);
        for (name, contents) in FILES {
            assert_eq!(read(&support, name), contents, "{name}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&support).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }

        // Emptied as dirhelper does: the folder stays, the files go.
        for (name, _) in FILES {
            std::fs::remove_file(support.join(name)).unwrap();
        }
        dir(Some(&support)).unwrap();
        for (name, contents) in FILES {
            assert_eq!(read(&support, name), contents, "{name} after deletion");
        }

        // The whole folder gone, one file stale.
        std::fs::remove_dir_all(&support).unwrap();
        dir(Some(&support)).unwrap();
        std::fs::write(support.join(MEMORY), "// another build").unwrap();
        dir(Some(&support)).unwrap();
        assert_eq!(read(&support, MEMORY), include_str!("memory.ts"));

        // Nothing but the files is left behind.
        let mut names: Vec<_> = std::fs::read_dir(&support)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        let mut expected: Vec<_> = FILES.iter().map(|(name, _)| name.to_string()).collect();
        expected.sort();
        assert_eq!(names, expected);
    }

    /// Without a configured folder the temp fallback is checked the same
    /// way: emptied, it is filled again.
    #[test]
    fn the_temp_fallback_is_checked_too() {
        let fallback = dir(None).unwrap();
        assert!(fallback.starts_with(std::env::temp_dir()), "{fallback:?}");
        std::fs::remove_file(fallback.join(CHAT_RENDERING)).unwrap();
        assert_eq!(dir(None).unwrap(), fallback);
        assert_eq!(
            read(&fallback, CHAT_RENDERING),
            include_str!("chat-rendering.ts")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_not_taken_for_the_folder() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = root.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let support = root.path().join("support");
        std::os::unix::fs::symlink(&elsewhere, &support).unwrap();
        assert!(dir(Some(&support)).is_err());
        assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
    }
}
