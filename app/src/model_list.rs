//! The model list (Juan 2027-01-01 task): the menu of models Rustia shows
//! comes from `~/.config/dsh-rs/models` — one path per line, empty lines
//! and lines starting with `#` skipped, a leading `~` the home folder. The
//! model in use is the first line of `~/.config/dsh-rs/model`, which
//! `tools/manifiestate_rust` reads at every start: [`choose`] writes that
//! file before the start and returns its old content, [`put_back`] puts
//! that content back (or removes the file when there was none). Both write
//! through a temporary file and a rename, so a start never sees a half
//! model file.

use std::path::{Path, PathBuf};

use crate::model_control;

/// One line of the list: the model's path, the name the menu shows and
/// whether the file is on disk.
pub struct ModelEntry {
    pub path: PathBuf,
    pub name: String,
    pub exists: bool,
}

/// The list file: `~/.config/dsh-rs/models`.
fn list_file() -> PathBuf {
    model_control::home().join(".config/dsh-rs/models")
}

/// The model file in use: `~/.config/dsh-rs/model`.
fn model_file() -> PathBuf {
    model_control::home().join(".config/dsh-rs/model")
}

/// The models of the list, in the order of the lines. No list file, or an
/// empty one: an empty list.
pub fn list() -> Vec<ModelEntry> {
    let Ok(text) = std::fs::read_to_string(list_file()) else {
        return Vec::new();
    };
    let home = model_control::home();
    let mut paths: Vec<PathBuf> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        paths.push(expand_tilde(line, &home));
    }
    // The short names first: when two entries share one short name, both
    // fall back to the file name without its extension.
    let shorts: Vec<String> = paths
        .iter()
        .map(|path| {
            let name = file_name(path);
            model_control::file_short_name(Some(&name), &name)
        })
        .collect();
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for short in &shorts {
        *counts.entry(short.clone()).or_insert(0) += 1;
    }
    let mut entries: Vec<ModelEntry> = Vec::with_capacity(paths.len());
    for (path, short) in paths.into_iter().zip(shorts) {
        let shown = if counts[&short] > 1 {
            file_stem(&path)
        } else {
            short
        };
        entries.push(ModelEntry {
            exists: path.exists(),
            name: shown,
            path,
        });
    }
    entries
}

/// A leading `~` is the home folder: the rest of the line is the path
/// under it. Any other line is the path as it stands.
fn expand_tilde(line: &str, home: &Path) -> PathBuf {
    match line.strip_prefix('~') {
        None => PathBuf::from(line),
        Some(rest) if rest.is_empty() => home.to_path_buf(),
        Some(rest) => home.join(rest.trim_start_matches('/')),
    }
}

/// The file name of the path, or the empty string when it has none.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The file name without its extension.
fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The model the menu picks: writes `path` to the model file and answers
/// with its old content, `None` when there was no file.
pub fn choose(path: &Path) -> Result<Option<String>, String> {
    let file = model_file();
    let old = match std::fs::read_to_string(&file) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(format!(
                "cannot read {}: {}",
                file.display(),
                err
            ))
        }
    };
    write_model_file(&file, &format!("{}\n", path.display()))?;
    Ok(old)
}

/// Puts back what [`choose`] returned: the old content, or the file
/// removed when there was none.
pub fn put_back(old: Option<String>) -> Result<(), String> {
    let file = model_file();
    match old {
        Some(text) => write_model_file(&file, &text),
        None => match std::fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!(
                "cannot remove {}: {}",
                file.display(),
                err
            )),
        },
    }
}

/// Writes `text` to `file` through a temporary file and a rename, making
/// the folder when it is missing: a start never sees a half model file.
fn write_model_file(file: &Path, text: &str) -> Result<(), String> {
    let folder = file
        .parent()
        .ok_or_else(|| format!("cannot take the folder of {}", file.display()))?;
    std::fs::create_dir_all(folder)
        .map_err(|err| format!("cannot create {}: {}", folder.display(), err))?;
    let tmp = folder.join(format!(
        ".{}.tmp",
        file.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("model")
    ));
    std::fs::write(&tmp, text)
        .map_err(|err| format!("cannot write {}: {}", tmp.display(), err))?;
    std::fs::rename(&tmp, file).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!(
            "cannot rename {} to {}: {}",
            tmp.display(),
            file.display(),
            err
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_control::HomeOverride;

    /// The home-override lock of these tests, the same pattern as the
    /// agents change's `AgentsHomeLock` (Juan 2026-12-29): that lock lives
    /// in a private module of `layout_test` and cannot be reached from
    /// here, so the tests below keep their own — they never run at once,
    /// and one test's fake home never moves under another.
    static MODEL_LIST_HOME_LOCK: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// The lock's guard: it releases the lock on drop, even on a panic.
    struct HomeLock;

    impl HomeLock {
        fn acquire() -> Self {
            use std::sync::atomic::Ordering as O;
            while MODEL_LIST_HOME_LOCK
                .compare_exchange(false, true, O::Acquire, O::Relaxed)
                .is_err()
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            HomeLock
        }
    }

    impl Drop for HomeLock {
        fn drop(&mut self) {
            use std::sync::atomic::Ordering as O;
            MODEL_LIST_HOME_LOCK.store(false, O::Release);
        }
    }

    /// A temp folder that removes itself when the test ends, even on
    /// failure.
    struct TempFolder(PathBuf);

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for TempFolder {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    /// A temporary folder for a fake home, unique per test name: the name
    /// carries the nanoseconds of the clock, so a folder left by an old
    /// run never collides.
    fn temp_dir(name: &str) -> TempFolder {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "dsh-model-list-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("the temporary folder is made");
        TempFolder(dir)
    }

    /// The list file of a fake home with `text`, and the models folder.
    fn write_list(dir: &Path, text: &str) {
        std::fs::create_dir_all(dir.join(".config/dsh-rs")).expect("the config folder");
        std::fs::write(dir.join(".config/dsh-rs/models"), text).expect("the list file");
        std::fs::create_dir_all(dir.join("models")).expect("the models folder");
    }

    /// The list: comments and empty lines skipped, a leading `~` the home
    /// folder, the name the short name of the file, `exists` the file's.
    #[test]
    fn the_list_skips_comments_and_empty_lines_and_expands_tilde() {
        let _lock = HomeLock::acquire();
        let dir = temp_dir("list");
        let _home = HomeOverride::set(&dir);
        write_list(
            &dir,
            "# a comment\n~/models/Swift-35B.gguf\n\n~/models/qwen4-35b-a3b.gguf\n",
        );
        // Only the first of the two files is on disk.
        std::fs::write(dir.join("models/Swift-35B.gguf"), b"x").expect("the model file");

        let entries = list();
        assert_eq!(entries.len(), 2, "the comment and the empty line are skipped");
        assert_eq!(entries[0].path, dir.join("models/Swift-35B.gguf"));
        assert_eq!(entries[0].name, "Swift");
        assert!(entries[0].exists);
        assert_eq!(entries[1].path, dir.join("models/qwen4-35b-a3b.gguf"));
        assert_eq!(entries[1].name, "qwen4-35b");
        assert!(!entries[1].exists);
    }

    /// Two entries with the same short name: both use the file name
    /// without its extension; a third, unique short name keeps it.
    #[test]
    fn two_entries_with_the_same_short_name_use_the_file_names() {
        let _lock = HomeLock::acquire();
        let dir = temp_dir("same-name");
        let _home = HomeOverride::set(&dir);
        write_list(
            &dir,
            "~/models/Swift-35B.gguf\n~/models/Swift-70B.gguf\n~/models/qwen4-35b-a3b.gguf\n",
        );

        let entries = list();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "Swift-35B");
        assert_eq!(entries[1].name, "Swift-70B");
        assert_eq!(entries[2].name, "qwen4-35b");
    }

    /// `choose` then `put_back` with an old file: the old content comes
    /// back exactly.
    #[test]
    fn choose_then_put_back_restores_the_old_model_file() {
        let _lock = HomeLock::acquire();
        let dir = temp_dir("choose-old");
        let _home = HomeOverride::set(&dir);
        write_list(&dir, "");
        let model = dir.join(".config/dsh-rs/model");
        std::fs::write(&model, "old-model\n").expect("the old model file");

        let new = dir.join("models/Swift-35B.gguf");
        let old = choose(&new).expect("the model file is written");
        assert_eq!(old.as_deref(), Some("old-model\n"));
        assert_eq!(
            std::fs::read_to_string(&model).expect("the model file"),
            format!("{}\n", new.display())
        );

        put_back(old).expect("the old content is written back");
        assert_eq!(std::fs::read_to_string(&model).expect("the model file"), "old-model\n");
    }

    /// `choose` then `put_back` without an old file: `choose` makes the
    /// folder, and `put_back` removes the file it wrote.
    #[test]
    fn choose_without_an_old_file_and_put_back_remove_the_file() {
        let _lock = HomeLock::acquire();
        let dir = temp_dir("choose-new");
        let _home = HomeOverride::set(&dir);
        // No config folder at all: `choose` must make it.
        let model = dir.join(".config/dsh-rs/model");
        assert!(!model.exists());

        let new = dir.join("models/Swift-35B.gguf");
        let old = choose(&new).expect("the model file is written");
        assert_eq!(old, None, "there was no model file");
        assert!(model.exists());

        put_back(old).expect("the file is removed");
        assert!(!model.exists(), "the model file is gone");
    }
}