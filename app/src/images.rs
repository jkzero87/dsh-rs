//! Images: thumbnails for the pasted `[image: <file>]` markers. The same
//! rules as `valid_markers` in `crates/dsh-agent/src/images.rs` decide which
//! markers count: a name of letters, digits, `-`, `_` and `.` only, no `..`,
//! one of the five image extensions, and an existing regular file — not a
//! symlink — in `~/.local/share/dsh-rs/images`. [`split_images`] returns the
//! text without the valid markers and the marker files in order; a marker
//! without a valid file behind it stays in the text.

use std::path::PathBuf;

/// The marker's opening raw text; a body without it needs no work.
const MARKER_PREFIX: &str = "[image: ";

/// The image formats a marker may name.
const FORMATS: [&str; 5] = [".png", ".jpg", ".jpeg", ".webp", ".gif"];

/// The images folder: `~/.local/share/dsh-rs/images`, `None` without a home.
fn images_dir() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".local/share/dsh-rs/images"))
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

/// The text without its valid markers, trimmed, and the marker files in
/// order. A marker without a valid file behind it stays in the text. A body
/// without `[image: ` returns at once without touching the disk.
pub(crate) fn split_images(text: &str) -> (String, Vec<PathBuf>) {
    if !text.contains(MARKER_PREFIX) {
        return (text.trim().to_string(), Vec::new());
    }
    let Some(dir) = images_dir() else {
        return (text.trim().to_string(), Vec::new());
    };
    let mut out = String::with_capacity(text.len());
    let mut paths = Vec::new();
    let mut from = 0usize;
    let mut copied = 0usize;
    while let Some(rel) = text[from..].find(MARKER_PREFIX) {
        let start = from + rel;
        let name_start = start + MARKER_PREFIX.len();
        let Some(close_rel) = text[name_start..].find(']') else {
            break;
        };
        let close = name_start + close_rel;
        from = close + 1;
        let name = &text[name_start..close];
        if !marker_name_ok(name) {
            continue;
        }
        let path = dir.join(name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        out.push_str(&text[copied..start]);
        copied = from;
        paths.push(path);
    }
    out.push_str(&text[copied..]);
    (out.trim().to_string(), paths)
}