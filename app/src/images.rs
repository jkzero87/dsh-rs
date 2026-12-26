//! Images: the pasted `[image: <file>]` markers. The same rules as
//! `valid_markers` in `crates/dsh-agent/src/images.rs` decide which markers
//! count: a name of letters, digits, `-`, `_` and `.` only, no `..`, one of
//! the five image extensions, and an existing regular file — not a symlink —
//! in `~/.local/share/dsh-rs/images`. [`image_marker`] holds the rule; the
//! attachments task (Juan 2026-12-25) splits stored text with
//! [`crate::attachments::split`], which shares the rule here.

use std::path::PathBuf;

/// The image formats a marker may name.
const FORMATS: [&str; 5] = [".png", ".jpg", ".jpeg", ".webp", ".gif"];

/// The images folder: `~/.local/share/dsh-rs/images`, `None` without a
/// home. Test builds (`cfg(test)`) get one temporary folder per test
/// process under `std::env::temp_dir()` instead, so the suite never
/// writes into the real folder (or needs the sandbox opened for it).
/// The name carries the nanoseconds of the clock, fixed once per process:
/// every test of the process shares the one folder, and a folder left by
/// an old run that reused the process id never collides with it.
pub(crate) fn images_dir() -> Option<PathBuf> {
    #[cfg(test)]
    {
        static NANOS: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
        let nanos = *NANOS.get_or_init(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("the clock is after the epoch")
                .as_nanos()
        });
        Some(std::env::temp_dir().join(format!(
            "dsh-rs-images-{}-{nanos}",
            std::process::id()
        )))
    }
    #[cfg(not(test))]
    {
        std::env::home_dir().map(|home| home.join(".local/share/dsh-rs/images"))
    }
}

/// The marker's name counts: letters, digits, `-`, `_` and `.` only, no `/`
/// and no `..`, ending in one of the five extensions.
fn marker_name_ok(name: &str) -> bool {
    if name.is_empty() || name.contains('/') || name.contains("..") {
        return false;
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return false;
    }
    FORMATS.iter().any(|ext| name.ends_with(ext))
}

/// The image marker's rule: the name counts ([`marker_name_ok`]) and the
/// file is there — a regular file that is not a symlink — in the images
/// folder. `Some` with the marker's full path when it counts, `None`
/// when it does not: a marker without a valid file behind it stays in the
/// text.
pub(crate) fn image_marker(name: &str) -> Option<PathBuf> {
    if !marker_name_ok(name) {
        return None;
    }
    let dir = images_dir()?;
    let path = dir.join(name);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return None;
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    Some(path)
}