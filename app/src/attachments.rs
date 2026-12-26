//! Attachments live beside the text, never in the text box (attachments
//! task, Juan 2026-12-25). A message or a draft stores as one string: the
//! text, then a blank line, then one marker per attachment, separated by
//! spaces — `[image: <name>]` as today, or the new `[file: <absolute
//! path>]`. [`join`] builds that form from the text and the view's
//! attachments; [`split`] reads it back. The engine finds the images by
//! their markers (`crates/dsh-agent/src/images.rs`), so the markers stay in
//! the stored form — the view just never shows them in the text box.

use std::path::{Path, PathBuf};

use super::images;

/// One attachment of a message or a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Attachment {
    /// An image saved in the images folder; the marker carries its plain
    /// name, as today.
    Image(PathBuf),
    /// Any other file — dropped or picked; the marker carries its absolute
    /// path and nothing is copied.
    File(PathBuf),
}

impl Attachment {
    /// The path the attachment holds — an image in the images folder, a
    /// file where it lives.
    pub(crate) fn path(&self) -> &PathBuf {
        match self {
            Attachment::Image(path) => path,
            Attachment::File(path) => path,
        }
    }
}

/// The image marker's opening raw text.
const IMAGE_PREFIX: &str = "[image: ";

/// The file marker's opening raw text.
const FILE_PREFIX: &str = "[file: ";

/// The stored form of a message or a draft: the text, then a blank line,
/// then one marker per attachment, separated by spaces. With no
/// attachments the text comes back as it is, trimmed. A file marker's body
/// escapes `%` as `%25` and `]` as `%5D` (the attachments fix, Juan
/// 2026-12-25); a path with neither keeps the marker as it is.
pub(crate) fn join(text: &str, attachments: &[Attachment]) -> String {
    let text = text.trim();
    if attachments.is_empty() {
        return text.to_string();
    }
    let markers: Vec<String> = attachments.iter().map(marker_of).collect();
    if text.is_empty() {
        return markers.join(" ");
    }
    format!("{text}\n\n{}", markers.join(" "))
}

/// The stored form back: the text with every counted marker out, trimmed,
/// and the attachments in their order. An image marker counts by the rules
/// of `images::image_marker` — a valid name and an existing regular file.
/// A file marker counts when its path is absolute and carries no control
/// character, even if the file no longer exists. Its body carries `%` as
/// `%25` and `]` as `%5D` (as [`join`] writes it): split decodes exactly
/// those two back, and any other `%` sequence stays as it is. A marker
/// that does not count stays in the text.
pub(crate) fn split(stored: &str) -> (String, Vec<Attachment>) {
    let mut out = String::with_capacity(stored.len());
    let mut attachments = Vec::new();
    let mut copied = 0usize;
    let mut from = 0usize;
    while let Some((prefix, start)) = next_marker(stored, from) {
        let body_start = start + prefix.len();
        let Some(close_rel) = stored[body_start..].find(']') else {
            break;
        };
        let close = body_start + close_rel;
        from = close + 1;
        let body = &stored[body_start..close];
        let attachment = match prefix {
            IMAGE_PREFIX => images::image_marker(body).map(Attachment::Image),
            _ => {
                let path = unescape_file_body(body);
                file_marker_ok(&path).then(|| Attachment::File(PathBuf::from(path)))
            }
        };
        let Some(attachment) = attachment else {
            continue;
        };
        out.push_str(&stored[copied..start]);
        copied = from;
        attachments.push(attachment);
    }
    out.push_str(&stored[copied..]);
    (out.trim().to_string(), attachments)
}

/// One attachment's marker.
fn marker_of(attachment: &Attachment) -> String {
    match attachment {
        Attachment::Image(path) => match path.file_name().and_then(|name| name.to_str()) {
            Some(name) => format!("{IMAGE_PREFIX}{name}]"),
            None => format!("{IMAGE_PREFIX}{}]", path.to_string_lossy()),
        },
        Attachment::File(path) => format!(
            "{FILE_PREFIX}{}]",
            escape_file_body(&path.to_string_lossy())
        ),
    }
}

/// The earliest marker of either kind at or after `from`, with its prefix.
fn next_marker(text: &str, from: usize) -> Option<(&'static str, usize)> {
    let rest = &text[from..];
    let image = rest.find(IMAGE_PREFIX);
    let file = rest.find(FILE_PREFIX);
    match (image, file) {
        (None, None) => None,
        (Some(image), None) => Some((IMAGE_PREFIX, from + image)),
        (None, Some(file)) => Some((FILE_PREFIX, from + file)),
        (Some(image), Some(file)) if image <= file => Some((IMAGE_PREFIX, from + image)),
        (Some(_), Some(file)) => Some((FILE_PREFIX, from + file)),
    }
}

/// A file marker counts when its path is absolute and carries no control
/// character. The file need not exist. The files task (Juan 2026-12-25)
/// asks it before adding a dropped or picked path.
pub(crate) fn file_marker_ok(body: &str) -> bool {
    !body.is_empty()
        && Path::new(body).is_absolute()
        && !body.chars().any(char::is_control)
}

/// A file path in a marker's body escapes `%` as `%25` and `]` as `%5D`,
/// so a path with a `]` cannot end the marker early; every other character
/// stays as it is (the attachments fix, Juan 2026-12-25).
fn escape_file_body(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    for ch in body.chars() {
        match ch {
            '%' => out.push_str("%25"),
            ']' => out.push_str("%5D"),
            _ => out.push(ch),
        }
    }
    out
}

/// The escape pair back, read left to right: `%25` to `%` and `%5D` to
/// `]`. Any other `%` sequence stays as it is.
fn unescape_file_body(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(index) = rest.find('%') {
        out.push_str(&rest[..index]);
        let tail = &rest[index + 1..];
        if let Some(after) = tail.strip_prefix("25") {
            out.push('%');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("5D") {
            out.push(']');
            rest = after;
        } else {
            out.push('%');
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file in the images folder for the image-marker tests; the file
    /// the marker needs must exist, so the test makes one and drops it.
    struct TempImage(Option<PathBuf>);

    impl TempImage {
        fn new(name: &str) -> Self {
            let path = images::images_dir().map(|dir| dir.join(name));
            if let Some(path) = &path {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(path, b"not really a png");
            }
            Self(path)
        }
    }

    impl Drop for TempImage {
        fn drop(&mut self) {
            if let Some(path) = &self.0 {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    #[test]
    fn join_with_no_attachments_is_the_text() {
        assert_eq!(join("  hola  ", &[]), "hola");
        assert_eq!(join("", &[]), "");
    }

    #[test]
    fn join_puts_the_markers_after_a_blank_line() {
        let attachments = vec![
            Attachment::Image(PathBuf::from("/tmp/x/zz-join-test.png")),
            Attachment::File(PathBuf::from("/tmp/y a.txt")),
        ];
        assert_eq!(
            join("hola", &attachments),
            "hola\n\n[image: zz-join-test.png] [file: /tmp/y a.txt]"
        );
        // No text: only the markers.
        assert_eq!(
            join("   ", &attachments),
            "[image: zz-join-test.png] [file: /tmp/y a.txt]"
        );
    }

    #[test]
    fn split_reads_the_stored_form_back() {
        let image = TempImage::new("zz-split-test.png");
        let stored = "hola\n\n[image: zz-split-test.png] [file: /tmp/zz-split.txt]";
        let (text, attachments) = split(stored);
        assert_eq!(text, "hola");
        assert_eq!(
            attachments,
            vec![
                Attachment::Image(image.0.clone().expect("images dir")),
                Attachment::File(PathBuf::from("/tmp/zz-split.txt")),
            ]
        );
    }

    #[test]
    fn join_then_split_gives_the_same_back() {
        let image = TempImage::new("zz-roundtrip-test.jpg");
        let attachments = vec![
            Attachment::File(PathBuf::from("/tmp/zz-roundtrip a.txt")),
            Attachment::Image(image.0.clone().expect("images dir")),
            Attachment::File(PathBuf::from("/tmp/zz-roundtrip-b.bin")),
        ];
        let text = "una línea\ndos";
        let stored = join(text, &attachments);
        let (back_text, back_attachments) = split(&stored);
        assert_eq!(back_text, text);
        assert_eq!(back_attachments, attachments);
        // With no text: the markers come back alone.
        let stored = join("", &attachments[..1]);
        let (back_text, back_attachments) = split(&stored);
        assert_eq!(back_text, "");
        assert_eq!(back_attachments, attachments[..1]);
    }

    #[test]
    fn join_then_split_holds_a_path_with_a_bracket() {
        // "]" ends a marker, so the body escapes it; the path comes back
        // whole, not cut at the first "]" (the attachments fix, Juan
        // 2026-12-25).
        let attachments = vec![Attachment::File(PathBuf::from("/tmp/zz/report[1].pdf"))];
        let stored = join("look", &attachments);
        assert!(
            stored.contains("[file: /tmp/zz/report[1%5D.pdf]"),
            "the marker did not escape the bracket: {stored:?}"
        );
        let (text, back) = split(&stored);
        assert_eq!(text, "look");
        assert_eq!(
            back,
            vec![Attachment::File(PathBuf::from("/tmp/zz/report[1].pdf"))]
        );
    }

    #[test]
    fn join_then_split_holds_a_percent_5d_name_and_keeps_other_percents() {
        // A path whose real name carries "%5D": join escapes its "%", so
        // the decode gives the real name back.
        let attachments = vec![Attachment::File(PathBuf::from("/tmp/zz/a%5Db.pdf"))];
        let stored = join("x", &attachments);
        let (text, back) = split(&stored);
        assert_eq!(text, "x");
        assert_eq!(
            back,
            vec![Attachment::File(PathBuf::from("/tmp/zz/a%5Db.pdf"))]
        );
        // Another "%" sequence is no escape pair: it stays as it is.
        let (text, back) = split("x [file: /tmp/zz/a%41b.txt]");
        assert_eq!(text, "x");
        assert_eq!(
            back,
            vec![Attachment::File(PathBuf::from("/tmp/zz/a%41b.txt"))]
        );
        // A plain "%" is no escape pair either: it stays.
        let attachments = vec![Attachment::File(PathBuf::from("/tmp/zz/100%.txt"))];
        let stored = join("x", &attachments);
        let (text, back) = split(&stored);
        assert_eq!(text, "x");
        assert_eq!(
            back,
            vec![Attachment::File(PathBuf::from("/tmp/zz/100%.txt"))]
        );
    }

    #[test]
    fn a_file_marker_counts_without_the_file_and_a_control_breaks_it() {
        // The file need not exist.
        let (text, attachments) = split("hola [file: /tmp/zz-missing.txt]");
        assert_eq!(text, "hola");
        assert_eq!(attachments, vec![Attachment::File(PathBuf::from("/tmp/zz-missing.txt"))]);
        // A relative path does not count: the marker stays in the text.
        let (text, attachments) = split("hola [file: zz-rel.txt]");
        assert_eq!(text, "hola [file: zz-rel.txt]");
        assert!(attachments.is_empty());
        // A path with a control character does not count either.
        let (text, attachments) = split("hola [file: /tmp/zz\n.txt]");
        assert_eq!(text, "hola [file: /tmp/zz\n.txt]");
        assert!(attachments.is_empty());
    }

    #[test]
    fn a_marker_without_a_valid_image_stays_in_the_text() {
        // No file behind it.
        let (text, attachments) = split("hola [image: zz-absent-test.png]");
        assert_eq!(text, "hola [image: zz-absent-test.png]");
        assert!(attachments.is_empty());
        // A name that is not valid.
        let (text, attachments) = split("hola [image: ../etc/passwd.png]");
        assert_eq!(text, "hola [image: ../etc/passwd.png]");
        assert!(attachments.is_empty());
        // An unterminated marker stays.
        let (text, attachments) = split("hola [image: zz-split-test.png");
        assert_eq!(text, "hola [image: zz-split-test.png");
        assert!(attachments.is_empty());
    }
}