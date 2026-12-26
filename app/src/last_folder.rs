//! The last folder a new session used (the 2026-12-22 audit). Started from
//! the desktop icon the app opens in $HOME, because its working directory
//! is $HOME: the folder a new session last used is remembered in a small
//! file in `~/.local/state/dsh-app`, written atomically, and becomes the
//! default when the app starts without an explicit folder and its working
//! directory is $HOME or /. A terminal start in another folder keeps
//! winning, as it always did.

use std::path::{Path, PathBuf};

/// The state directory: `~/.local/state/dsh-app`. `None` when HOME is not
/// set — then nothing is remembered and every default start falls to $HOME.
fn state_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| {
        Path::new(&home)
            .join(".local")
            .join("state")
            .join("dsh-app")
    })
}

/// The working directory is a default start — $HOME or `/` — the desktop-
/// icon launch the audit fixes. Compared as paths, so a trailing slash on
/// $HOME does not defeat it.
pub fn is_default_start(cwd: &str, home: &str) -> bool {
    cwd == "/" || (!home.is_empty() && Path::new(cwd) == Path::new(home))
}

/// Remember `folder` as the last folder used in a new session: the file is
/// written to a temporary name first and renamed into place, so a crash
/// mid-write leaves the old memory in place. Best effort: a failure says
/// nothing and keeps the old memory.
pub fn remember(folder: &str) {
    if let Some(dir) = state_dir() {
        let _ = remember_in(&dir, folder);
    }
}

/// Remember `folder` in `dir` (the testable half of [`remember`]).
fn remember_in(dir: &Path, folder: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("last-folder.{}.tmp", std::process::id()));
    std::fs::write(&tmp, folder)?;
    std::fs::rename(&tmp, dir.join("last-folder"))
}

/// The last remembered folder, if the file is there and holds one. The
/// content is the folder's path as written; surrounding whitespace is
/// trimmed so a hand-edited file with a newline still reads.
fn recall_in(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("last-folder")).ok()?;
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// The folder the app starts in when it was launched without an explicit
/// folder: a start that is not a default one wins as it always did; a
/// default one ($HOME or /) takes the last folder used in a new session
/// when it still exists, else $HOME.
pub fn startup_folder(cwd: &str, home: &str) -> String {
    match state_dir() {
        Some(dir) => startup_folder_in(cwd, home, &dir),
        None if is_default_start(cwd, home) => home.to_string(),
        None => cwd.to_string(),
    }
}

/// The decision in [`startup_folder`], with the state directory given: the
/// testable half, so the tests never touch the real `~/.local/state`.
fn startup_folder_in(cwd: &str, home: &str, dir: &Path) -> String {
    if !is_default_start(cwd, home) {
        return cwd.to_string();
    }
    match recall_in(dir) {
        // The remembered folder must still exist as a folder.
        Some(folder) if Path::new(&folder).is_dir() => folder,
        _ => home.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{is_default_start, recall_in, remember_in, startup_folder_in};

    /// A temp folder that removes itself when the test ends, even on
    /// failure.
    struct TempFolder(std::path::PathBuf);

    impl TempFolder {
        fn new(path: std::path::PathBuf) -> Self {
            TempFolder(path)
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for TempFolder {
        type Target = std::path::PathBuf;
        fn deref(&self) -> &std::path::PathBuf {
            &self.0
        }
    }

    impl AsRef<std::path::Path> for TempFolder {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl AsRef<std::ffi::OsStr> for TempFolder {
        fn as_ref(&self) -> &std::ffi::OsStr {
            self.0.as_os_str()
        }
    }

    /// A fresh temporary state directory for one test: the name carries the
    /// nanoseconds of the clock, so a folder left by an old run never
    /// collides.
    fn temp_dir(tag: &str) -> TempFolder {
        let dir = std::env::temp_dir().join(format!(
            "dsh-app-last-folder-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempFolder::new(dir)
    }

    /// A remembered folder is written and read back, exactly.
    #[test]
    fn remember_writes_and_recall_reads_it_back() {
        let dir = temp_dir("roundtrip");
        let home = "/home/jk";
        remember_in(&dir, home).unwrap();
        assert_eq!(recall_in(&dir).as_deref(), Some(home));
        // The file sits beside its temporary sibling, under the state dir.
        assert!(dir.join("last-folder").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Case 1: started from the desktop icon (working directory $HOME),
    /// without an explicit folder: the last folder used in a new session is
    /// the default, when it still exists.
    #[test]
    fn a_default_start_takes_the_remembered_folder() {
        let dir = temp_dir("home-start");
        let used = temp_dir("used-folder");
        remember_in(&dir, used.to_str().unwrap()).unwrap();
        let home = "/home/jk";
        assert_eq!(
            startup_folder_in(home, home, &dir),
            used.to_str().unwrap()
        );
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&used).unwrap();
    }

    /// Case 2: the same, for a working directory of `/` — the desktop icon
    /// can start there too.
    #[test]
    fn a_root_start_takes_the_remembered_folder() {
        let dir = temp_dir("root-start");
        let used = temp_dir("used-folder-2");
        remember_in(&dir, used.to_str().unwrap()).unwrap();
        let home = "/home/jk";
        assert_eq!(
            startup_folder_in("/", home, &dir),
            used.to_str().unwrap()
        );
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&used).unwrap();
    }

    /// Case 3: a default start with no memory falls to $HOME.
    #[test]
    fn a_default_start_without_memory_falls_to_home() {
        let dir = temp_dir("no-memory");
        let home = "/home/jk";
        assert_eq!(startup_folder_in(home, home, &dir), home);
        assert_eq!(startup_folder_in("/", home, &dir), home);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Case 4: the remembered folder no longer exists: $HOME, not the dead
    /// path.
    #[test]
    fn a_default_start_ignores_a_folder_that_no_longer_exists() {
        let dir = temp_dir("dead-folder");
        let home = "/home/jk";
        let dead = std::env::temp_dir().join(format!(
            "dsh-app-last-folder-dead-{}-gone",
            std::process::id()
        ));
        remember_in(&dir, dead.to_str().unwrap()).unwrap();
        assert!(!dead.exists(), "the test needs a path that does not exist");
        assert_eq!(startup_folder_in(home, home, &dir), home);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Case 5: started from a terminal in another folder, that folder wins
    /// — the memory is not consulted at all.
    #[test]
    fn a_terminal_start_wins_over_the_memory() {
        let dir = temp_dir("terminal");
        let used = temp_dir("used-folder-3");
        remember_in(&dir, used.to_str().unwrap()).unwrap();
        let terminal = "/home/jk/work";
        assert_eq!(
            startup_folder_in(terminal, "/home/jk", &dir),
            terminal
        );
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&used).unwrap();
    }

    /// The default-start check: $HOME (with or without a trailing slash)
    /// and `/` are default starts; anything else is not.
    #[test]
    fn the_default_start_check() {
        assert!(is_default_start("/home/jk", "/home/jk"));
        assert!(is_default_start("/home/jk/", "/home/jk"));
        assert!(is_default_start("/", "/home/jk"));
        assert!(!is_default_start("/home/jk/work", "/home/jk"));
        assert!(!is_default_start("/home/jk2", "/home/jk"));
    }
}