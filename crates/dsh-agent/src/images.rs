//! Pasted images: a user message carries the marker `[image: <file>]`, a
//! plain-text name of a file in `~/.local/share/dsh-rs/images/`. A tool
//! message counts only when its whole content is the exact two lines a
//! `read_image` result carries; any other tool output stays plain text. The
//! conversation, the session log and compaction keep the marker; only the
//! bytes that go to the model server carry the image. [`expand_images`] runs
//! on the request right before the HTTP client: every user message whose
//! text holds a marker with a real file behind it has its `content` string
//! replaced by an array — the full original text as one `text` part, then
//! one `image_url` part per marker, each a base64 data URL. Every other
//! byte of the body stays identical; a marker without a valid file behind
//! it stays plain text.

use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};

use crate::compaction::CHECKPOINT_PREAMBLE;

/// The marker's opening raw text; a body without it needs no work.
const MARKER_PREFIX: &str = "[image: ";
/// The raw text a real user message starts with. Quotes inside other strings
/// are escaped in the body, so this only matches real message boundaries.
const USER_PREFIX: &str = "{\"role\":\"user\",\"content\":\"";
/// The raw text a real tool message starts with; like [`USER_PREFIX`], it
/// only matches a real message boundary.
const TOOL_PREFIX: &str = "{\"role\":\"tool\",\"content\":\"";
/// The image formats a marker may name, with the data URL mime.
const FORMATS: [(&str, &str); 5] = [
    (".png", "image/png"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".webp", "image/webp"),
    (".gif", "image/gif"),
];

/// The images folder: `~/.local/share/dsh-rs/images`, `None` without a home.
pub(crate) fn images_dir() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".local/share/dsh-rs/images"))
}

/// The 64-bit hash of `bytes` — the std hasher, so the image needs no crate
/// of its own. The same picture hashes to the same number.
fn content_hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Store one image's bytes in `dir` under `read-<16 hex digits>.<ext>`, the
/// digits the content hash: the same picture is stored once. The write goes
/// through a temporary name and a rename, so a reader never sees a half
/// file. Returns the file name the marker carries.
pub fn store_image(dir: &Path, bytes: &[u8], ext: &str) -> std::io::Result<String> {
    let name = format!("read-{:016x}.{ext}", content_hash(bytes));
    let path = dir.join(&name);
    if let Ok(meta) = fs::symlink_metadata(&path)
        && meta.is_file()
        && !meta.file_type().is_symlink()
    {
        // Already stored: the hash says the content is the same.
        return Ok(name);
    }
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, &path)?;
    Ok(name)
}

/// One marker of `text` that counts: the mime of its format. The name uses
/// letters, digits, `-`, `_` and `.` only, holds no `/` and no `..`, and
/// ends in one of the five extensions; anything else is plain text.
fn marker_mime(name: &str) -> Option<&'static str> {
    if name.is_empty() || name.contains('/') || name.contains("..") {
        return None;
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    FORMATS
        .iter()
        .find(|(ext, _)| name.ends_with(ext))
        .map(|(_, mime)| *mime)
}

/// The valid markers of `text`, in order: each name's file exists in `dir`
/// as a regular file, not a symlink, and its bytes are here.
fn valid_markers(text: &str, dir: &Path) -> Vec<(&'static str, Vec<u8>)> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = text[from..].find(MARKER_PREFIX) {
        let name_start = from + rel + MARKER_PREFIX.len();
        let Some(close_rel) = text[name_start..].find(']') else {
            break;
        };
        let close = name_start + close_rel;
        let name = &text[name_start..close];
        from = close + 1;
        let Some(mime) = marker_mime(name) else {
            continue;
        };
        let path = dir.join(name);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        out.push((mime, bytes));
    }
    out
}

/// The index of the quote that closes the JSON string whose opening quote
/// sits at `start`, or `None` when the string never closes. Escapes inside
/// the string are skipped, so an escaped quote does not close it.
fn json_string_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// The standard base64 alphabet.
const B64_ALPHABET: [u8; 64] = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The base64 of `data`, with padding: the small encoder of this file, so
/// the image bytes need no crate of their own.
fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let (chunks, rest) = data.as_chunks::<3>();
    for &chunk in chunks {
        let n =
            u32::from(chunk[0]) << 16 | u32::from(chunk[1]) << 8 | u32::from(chunk[2]);
        out.push(B64_ALPHABET[(n >> 18) as usize & 0x3f] as char);
        out.push(B64_ALPHABET[(n >> 12) as usize & 0x3f] as char);
        out.push(B64_ALPHABET[(n >> 6) as usize & 0x3f] as char);
        out.push(B64_ALPHABET[n as usize & 0x3f] as char);
    }
    match rest {
        [] => {}
        [b0] => {
            let n = u32::from(*b0) << 16;
            out.push(B64_ALPHABET[(n >> 18) as usize & 0x3f] as char);
            out.push(B64_ALPHABET[(n >> 12) as usize & 0x3f] as char);
            out.push_str("==");
        }
        rest => {
            let n = u32::from(rest[0]) << 16 | u32::from(rest[1]) << 8;
            out.push(B64_ALPHABET[(n >> 18) as usize & 0x3f] as char);
            out.push(B64_ALPHABET[(n >> 12) as usize & 0x3f] as char);
            out.push(B64_ALPHABET[(n >> 6) as usize & 0x3f] as char);
            out.push('=');
        }
    }
    out
}

/// The new `content` of one user or tool message: the full original text
/// as the first `text` part, then one `image_url` part per valid marker,
/// each its base64 data URL. Compact, like the rest of the body.
fn content_with_images(text: &str, markers: &[(&'static str, Vec<u8>)]) -> String {
    let mut out = String::from("[{\"type\":\"text\",\"text\":");
    out.push_str(&crate::json_string(text));
    out.push('}');
    for (mime, bytes) in markers {
        out.push_str(",{\"type\":\"image_url\",\"image_url\":{\"url\":\"data:");
        out.push_str(mime);
        out.push_str(";base64,");
        out.push_str(&base64_encode(bytes));
        out.push_str("\"}}");
    }
    out.push(']');
    out
}

/// Whether a tool message's decoded content is exactly the two lines a
/// `read_image` result carries: an `Image read: ` line, then one marker
/// line `[image: <name>]` whose name is a valid image name. Any other
/// tool output stays plain text, even when it happens to hold a marker.
fn is_read_image_result(decoded: &str) -> bool {
    let mut lines = decoded.split('\n');
    let (Some(first), Some(second), None) = (lines.next(), lines.next(), lines.next()) else {
        return false;
    };
    if !first.starts_with("Image read: ") {
        return false;
    }
    let Some(name) = second
        .strip_prefix(MARKER_PREFIX)
        .and_then(|name| name.strip_suffix(']'))
    else {
        return false;
    };
    marker_mime(name).is_some()
}

/// Expands the image markers of a request body: see the module docs. The
/// body comes back borrowed when it holds no `[image: ` at all; otherwise
/// each user message that carries a valid marker gets its content string
/// replaced by the array, and every other byte stays identical.
pub fn expand_images(body: &str) -> Cow<'_, str> {
    match images_dir() {
        Some(dir) => expand_images_in(body, &dir),
        None => Cow::Borrowed(body),
    }
}

/// Like [`expand_images`], with the images folder as an argument, as the
/// tests pass their own. A tool message counts only when its whole decoded
/// content is the exact two lines a `read_image` result carries; user
/// messages keep their behaviour byte for byte.
pub fn expand_images_in<'a>(body: &'a str, dir: &Path) -> Cow<'a, str> {
    if !body.contains(MARKER_PREFIX) {
        return Cow::Borrowed(body);
    }
    // The edits live in the original body: the raw prefixes only match real
    // user and tool messages, and each replaced region is disjoint from the
    // others.
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut from = 0usize;
    while from < body.len() {
        let user_at = body[from..].find(USER_PREFIX);
        let tool_at = body[from..].find(TOOL_PREFIX);
        let (rel, prefix, is_user) = match (user_at, tool_at) {
            (Some(a), Some(b)) if a <= b => (a, USER_PREFIX, true),
            (Some(_), Some(b)) => (b, TOOL_PREFIX, false),
            (Some(a), None) => (a, USER_PREFIX, true),
            (None, Some(b)) => (b, TOOL_PREFIX, false),
            (None, None) => break,
        };
        // The prefix ends with the content string's opening quote.
        let str_start = from + rel + prefix.len() - 1;
        let Some(close) = json_string_end(body, str_start) else {
            break;
        };
        from = close + 1;
        let Ok(decoded) = serde_json::from_str::<String>(&body[str_start..=close]) else {
            continue;
        };
        if is_user {
            // A checkpoint's content is engine text, never a user's paste.
            if decoded.starts_with(CHECKPOINT_PREAMBLE) {
                continue;
            }
        } else if !is_read_image_result(&decoded) {
            continue;
        }
        let markers = valid_markers(&decoded, dir);
        if markers.is_empty() {
            continue;
        }
        edits.push((str_start, close, content_with_images(&decoded, &markers)));
    }
    if edits.is_empty() {
        return Cow::Borrowed(body);
    }
    let mut out = String::with_capacity(body.len());
    let mut pos = 0usize;
    for (start, close, content) in edits {
        out.push_str(&body[pos..start]);
        out.push_str(&content);
        pos = close + 1;
    }
    out.push_str(&body[pos..]);
    Cow::Owned(out)
}