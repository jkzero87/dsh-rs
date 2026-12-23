/// What a Send resolves to: an on-demand compaction, the local commands
/// (`/new`, `/stop`, `/folder`, `/effort`, `/help`), an unknown slash command
/// (rejected with a muted line, the text kept), or an ordinary message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SendKind {
    /// An ordinary message.
    Message,
    /// `/compact`, optionally with the text to preserve.
    Compact(Option<String>),
    /// `/new`: start a new session.
    New,
    /// `/stop`: stop the running turn.
    Stop,
    /// `/folder`: choose the session folder (only before the first message).
    Folder,
    /// `/effort <level>`: the level typed after the command; empty or invalid
    /// when the argument is missing or not one of low/high/xhigh.
    Effort(String),
    /// `/help`: show the command list as one muted notice.
    Help,
    /// Sessions task STEP 3: `/rename` (alone: the row's label becomes the
    /// rename field) or `/rename <name>` (the new title sent right away).
    Rename(String),
    /// Sessions task STEP 3: `/export` — the session on screen's Markdown
    /// to the download folder.
    Export,
    /// A one-word `/…` that is not a known command and not a path.
    UnknownCommand,
}

/// Classify a trimmed Send. `/compact` and `/compact <text>` (also across a
/// line break) compact on demand; `/new`, `/stop`, `/folder` and `/help` are
/// commands with no argument; `/effort` and `/effort <level>` carry the effort;
/// `/rename` alone and `/rename <name>` rename the session on screen, and
/// `/export` exports it (sessions task STEP 3);
/// a single word starting with `/` that is none of these and not a path is an
/// unknown command; everything else is a message. `/compactar` and a `/compact`
/// inside a sentence stay ordinary messages.
pub(crate) fn classify_send(text: &str) -> SendKind {
    if text == "/compact" {
        return SendKind::Compact(None);
    }
    if let Some(rest) = text.strip_prefix("/compact ") {
        return SendKind::Compact(Some(rest.trim().to_string()));
    }
    if let Some(rest) = text.strip_prefix("/compact\n") {
        return SendKind::Compact(Some(rest.trim().to_string()));
    }
    if text == "/new" {
        return SendKind::New;
    }
    if text == "/stop" {
        return SendKind::Stop;
    }
    if text == "/folder" {
        return SendKind::Folder;
    }
    if text == "/help" {
        return SendKind::Help;
    }
    // Sessions task STEP 3: `/rename` (alone) and `/rename <name>` carry
    // the session on screen's new title; `/export` writes it to the
    // download folder.
    if text == "/export" {
        return SendKind::Export;
    }
    if text == "/rename" {
        return SendKind::Rename(String::new());
    }
    if let Some(rest) = text.strip_prefix("/rename ") {
        return SendKind::Rename(rest.trim().to_string());
    }
    if let Some(rest) = text.strip_prefix("/effort") {
        // `/effort` alone, or `/effort` followed by whitespace and the level.
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            return SendKind::Effort(rest.trim().to_string());
        }
    }
    if is_unknown_command(text) {
        return SendKind::UnknownCommand;
    }
    SendKind::Message
}

/// True for a single word that starts with `/`, is not a known command (it does
/// not begin with `/compact`, and is not one of the no-argument commands or
/// `/effort`) and is not a path (no `/` after the first character, as in
/// `/home/x`).
pub(crate) fn is_unknown_command(text: &str) -> bool {
    if !text.starts_with('/') || text.chars().any(char::is_whitespace) {
        return false;
    }
    if text.starts_with("/compact") {
        return false;
    }
    if matches!(text, "/new" | "/stop" | "/folder" | "/help" | "/effort") {
        return false;
    }
    !text[1..].contains('/')
}

/// The 2026-12-21 audit's expansion, as the file tools do it: a path that is
/// exactly "~" or starts with "~/" means the home folder; "~user" and a "~"
/// in the middle stay as they are.
fn expand_home_tilde(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    if path == "~" {
        return home;
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return format!("{}/{rest}", home.trim_end_matches('/'));
    }
    path.to_string()
}

/// The 2026-12-21 audit, fixed in the 2026-12-22 audit: when the text to
/// send contains "Repo: <path>", the path ends at the first comma,
/// whitespace or line end — a path in quotes or backticks may hold spaces
/// and ends at its closing character — and a trailing period is not part of
/// it. When that path (with ~ expanded) is neither the session folder nor
/// contains it, the first Send does not send: this returns the muted line
/// shown above the composer, which names only the two paths. A second Send
/// with the same text goes through (the caller compares with the line it
/// stored), and editing the text clears it.
pub(crate) fn repo_warning(text: &str, folder: &str) -> Option<String> {
    const MARKER: &str = "Repo: ";
    let start = text.find(MARKER)? + MARKER.len();
    let named = named_repo_path(&text[start..])?;
    if named.is_empty() {
        return None;
    }
    let expanded = expand_home_tilde(named);
    let folder = expand_home_tilde(folder);
    let named_path = std::path::Path::new(&expanded);
    let folder_path = std::path::Path::new(&folder);
    // Silent only when the session folder is the named folder or inside it:
    // a session in $HOME naming ~/dsh-rs is a warning, not the session's own
    // ground (the 2026-12-22 audit — the old check also went silent when the
    // named folder was inside the session folder).
    if named_path == folder_path || folder_path.starts_with(named_path) {
        return None;
    }
    Some(format!(
        "This task names {named} but this session's folder is {folder}. Press Send again to send it anyway."
    ))
}

/// The repo path that follows the "Repo: " marker. It ends at the first
/// comma, whitespace or line end; a path opened with a quote or backtick
/// (`"`, `'`, `` ` ``) may hold spaces and ends at its matching closing
/// character. An unquoted path drops a trailing period — the end of a
/// sentence, not part of the path. `None` means nothing usable follows the
/// marker (an unclosed quote names no path).
pub(crate) fn named_repo_path(rest: &str) -> Option<&str> {
    let rest = rest.trim_start();
    match rest.chars().next() {
        Some(q @ ('"' | '\'' | '`')) => {
            // The path runs to the next occurrence of the same quote.
            let after = &rest[1..];
            let end = after.find(q)?;
            Some(&rest[1..1 + end])
        }
        _ => {
            let end = rest
                .find(|c: char| c == ',' || c.is_whitespace())
                .unwrap_or(rest.len());
            Some(rest[..end].trim_end_matches('.'))
        }
    }
}
