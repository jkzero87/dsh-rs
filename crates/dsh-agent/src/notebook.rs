//! The notebook: a working memory that survives compaction (2026-12-24).
//!
//! When a compaction replaces old messages with a summary, the model reads
//! the same files again: 26% of what `read` returned in the sessions with a
//! compaction. The engine keeps a map of the files the session read, edited
//! or wrote, and puts it in front of the model after each compaction, as one
//! user message at the END of the conversation (kind [`NOTEBOOK_KIND`]).
//! There is no tool to call and no read is refused.
//!
//! The message has two parts. The map is the engine's. The findings are the
//! model's own lines, written in the summary call that already exists
//! ([`FINDINGS_INSTRUCTION`]), taken out of the summary and kept word for
//! word: no later compaction summarizes them again.
//!
//! The state is a fold of the session's own events ([`Notebook::fold`]): the
//! live [`crate::session_log::SessionWriter`] feeds it every event it writes
//! and [`crate::session_store::replay_log`] feeds it every event it reads, so
//! a resumed session holds the notebook the live one held. The delivered text
//! depends on the files on disk, but it is in the log as a user message: a
//! resume never renders it again.
//!
//! Line numbers: the ranges are the ones the session saw, in the numbering of
//! that moment. The symbols are read from the file at delivery, so their line
//! numbers are the current ones.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use dsh_protocol::EventData;
use serde_json::{Value, json};

use crate::forget::Ledger;
use crate::session_store::block_text;

/// The `source.kind` of the delivered message.
pub const NOTEBOOK_KIND: &str = "notebook";
/// The first line of every delivered message; the compactor knows the
/// message by it.
pub const NOTEBOOK_HEAD: &str = "These are your own notes from this session, kept by the harness across context compactions: use them to open the exact range you need instead of reading whole files again.";
/// The size limit of one delivered message, in characters.
pub const NOTEBOOK_MAX_CHARS: usize = 8_000;
/// Files over this size are left out of the map.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// The characters of symbols one file may take, so one large file does not
/// use the room of all the others.
const FILE_SYMBOL_CHARS: usize = 1_000;
/// A function longer than this lists its first-level `let` lines too.
const LONG_FUNCTION_LINES: usize = 200;
/// The part of the message the findings may take, so the map always has the
/// rest. Over it the oldest findings are left out of the message.
pub const FINDINGS_MAX_CHARS: usize = 5_000;
/// The log event that carries the findings of one summary.
pub const FINDINGS_EVENT: &str = "compaction/findings";
/// What the summary instruction asks for when the notebook is on.
pub const FINDINGS_INSTRUCTION: &str = "- End with a block between <findings> and </findings>, at most 15 lines, one note per line. The harness keeps these lines word for word for the rest of the session. Write what you would not want to find out again:\n  - `path` `symbol`: the fact, and why it matters.\n  - Decided: the decision, and its reason.\n  - Ruled out: what does not work or is not the cause, and the evidence.\n  - OPEN: a question that is not settled yet. Never write an open question as a conclusion.\n  Do not repeat in the checkpoint text what the block says, and leave out lines your notes already have.\n";
/// What the note before a prune (2026-12-27) asks for: the whole understanding
/// of the conversation that is about to leave, in one block.
pub const NOTE_INSTRUCTION: &str = "Older file reads and command outputs are about to leave this conversation to free space. Before they go, write what you understood, so you do not have to read it all again. Do not call a tool. Answer only with a block between <findings> and </findings>, at most 12 lines, one note per line. Leave out what your notes above already say:\n- `path` `symbol`: the fact, and why it matters.\n- Decided: the decision, and its reason.\n- Ruled out: what does not work, and the evidence.\n- OPEN: a question that is not settled yet.";
/// The lines one note may carry.
const NOTE_MAX_LINES: usize = 12;
const FINDINGS_OPEN: &str = "<findings>";
const FINDINGS_CLOSE: &str = "</findings>";
const FINDINGS_HEADING: &str = "Findings, in your own words:";
const STALE_MARK: &str = " (file changed since this note)";
/// The room kept for the line that counts what was left out.
const NOTE_ROOM: usize = 80;
/// The end of a range that runs to the end of the file (`cat FILE`).
const TO_END: usize = usize::MAX;

const MAP_HEADING: &str = "Files you used, edited and most recent first. The line ranges are the ones you saw then; the symbols carry their current line numbers:";

/// The part of a file one call showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// Lines `first..=last`, 1-based; the last may be the end of the file.
    Lines(usize, usize),
    /// The last N lines (`tail`): only the file on disk says which.
    Last(usize),
}

/// One place of a file the session used.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    Read(Seen),
    /// The `new_string` of an edit: the file on disk says where it is now.
    Edit(String),
}

#[derive(Debug, Default, Clone)]
struct FileNotes {
    /// Sorted, merged, 1-based and inclusive.
    ranges: Vec<(usize, usize)>,
    /// The places in the order of their last use, the most recent last: they
    /// choose the symbols.
    places: Vec<Place>,
    /// The longest `tail` seen, 0 for none.
    last_lines: usize,
    edited: bool,
    /// The order of its last use among all uses of the session.
    order: u64,
}

/// One line the model wrote in a summary's findings block.
#[derive(Debug, Clone)]
struct Finding {
    line: String,
    /// The file the line names and its hash when the line was written.
    file: Option<(PathBuf, String)>,
}

/// Why a delivery is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    Prune,
    Summary,
}

/// One rendered message, with the files its map names.
pub struct Rendered {
    pub text: String,
    pub files: Vec<PathBuf>,
}

/// The notebook of one session.
#[derive(Debug, Clone)]
pub struct Notebook {
    cwd: PathBuf,
    home: String,
    files: HashMap<PathBuf, FileNotes>,
    /// In the order they were written, without duplicates.
    findings: Vec<Finding>,
    /// The calls that wait for their result: name and arguments by call id.
    calls: HashMap<String, (String, String)>,
    /// Steps of the whole session, every turn included.
    step: u64,
    uses: u64,
    pending: Option<Pending>,
    /// A note was written before a prune (2026-12-27) and has not been
    /// delivered since: the prune delivery carries its lines. Part of the
    /// fold, so a resumed session holds the one the live session held.
    note_pending: bool,
    /// The step of the last prune batch.
    last_prune: Option<u64>,
    /// What stands whole in the conversation, and what the model used of it.
    ledger: Ledger,
}

impl Notebook {
    /// An empty notebook of a session that runs in `cwd`.
    pub fn new(cwd: &Path) -> Self {
        Notebook {
            cwd: cwd.to_path_buf(),
            home: std::env::var("HOME").unwrap_or_default(),
            files: HashMap::new(),
            findings: Vec::new(),
            calls: HashMap::new(),
            step: 0,
            uses: 0,
            pending: None,
            note_pending: false,
            last_prune: None,
            ledger: Ledger::default(),
        }
    }

    /// Folds one session event. Live and resumed sessions both come through
    /// here, with the same events in the same order.
    pub fn fold(&mut self, ty: &str, data: &EventData) {
        self.ledger.fold(data);
        match data {
            EventData::Unknown(data) if ty == FINDINGS_EVENT => {
                self.note_pending = true;
                self.add_findings(data);
            }
            EventData::StepStart(_) => self.step += 1,
            EventData::ToolCall(call)
                if matches!(call.name.as_str(), "read" | "edit" | "write" | "bash") =>
            {
                self.calls.insert(
                    call.call_id.clone(),
                    (call.name.clone(), call.arguments.clone()),
                );
            }
            EventData::ToolResult(result) => {
                let id = result
                    .message
                    .get("source")
                    .and_then(|source| source.get("callId"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Some((name, arguments)) = self.calls.remove(id) else {
                    return;
                };
                if result.message.get("isError").and_then(Value::as_bool) == Some(true) {
                    return;
                }
                let text = block_text(result.message.get("content").unwrap_or(&Value::Null));
                self.observe(&name, &arguments, &text);
            }
            // The model was asked: what was due has been delivered, or there
            // was nothing to deliver, and the note went with it.
            EventData::AssistantMessage(_) => {
                self.pending = None;
                self.note_pending = false;
            }
            EventData::UserMessage(message)
                if message.source.get("kind").and_then(Value::as_str) == Some(NOTEBOOK_KIND) =>
            {
                self.delivered();
            }
            EventData::CompactionSummary(_) => self.pending = Some(Pending::Summary),
            EventData::CompactionPrune(_) => {
                self.last_prune = Some(self.step);
                self.pending.get_or_insert(Pending::Prune);
            }
            _ => {}
        }
    }

    /// The findings of one summary as the log records them: every line with
    /// the file it names and that file's hash now, so a resumed session can
    /// tell later whether the file changed.
    pub fn findings_record(&self, lines: &[String]) -> Value {
        let record = lines.iter().map(|line| {
            let mut entry = json!({"line": line});
            if let Some(path) = self.named_file(line)
                && let Some(hash) = file_hash(&path)
            {
                entry["path"] = json!(path.to_string_lossy());
                entry["hash"] = json!(hash);
            }
            entry
        });
        Value::Array(record.collect())
    }

    fn add_findings(&mut self, data: &Value) {
        let entries = data.get("findings").and_then(Value::as_array);
        for entry in entries.into_iter().flatten() {
            let text = |key: &str| entry.get(key).and_then(Value::as_str);
            let Some(line) = text("line") else { continue };
            if self.findings.iter().any(|finding| finding.line == line) {
                continue;
            }
            self.findings.push(Finding {
                line: line.to_string(),
                file: text("path")
                    .zip(text("hash"))
                    .map(|(path, hash)| (PathBuf::from(path), hash.to_string())),
            });
        }
    }

    /// The file one finding names: its first word in backticks, as a path
    /// that exists or as the end of the path of exactly one file of the map.
    fn named_file(&self, line: &str) -> Option<PathBuf> {
        let name = line.split('`').nth(1)?.trim();
        // `src/a.rs:120` names the file too.
        let name = name.split(':').next().filter(|name| !name.is_empty())?;
        let path = self.resolve(&self.cwd, name);
        if path.is_file() {
            return Some(path);
        }
        let mut matches = self.files.keys().filter(|path| path.ends_with(name));
        match (matches.next(), matches.next()) {
            (Some(path), None) => Some(path.clone()),
            _ => None,
        }
    }

    /// The findings part of the message, empty when there are none.
    fn findings_text(&self, disk: bool) -> String {
        let mut kept: Vec<String> = Vec::new();
        let mut size = char_count(FINDINGS_HEADING) + NOTE_ROOM;
        // One hash per file, however many lines name it.
        let mut hashes: HashMap<&Path, Option<String>> = HashMap::new();
        for finding in self.findings.iter().rev() {
            let mut line = finding.line.clone();
            if disk && let Some((path, hash)) = &finding.file {
                let now = hashes.entry(path).or_insert_with(|| file_hash(path));
                if now.as_ref() != Some(hash) {
                    line.push_str(STALE_MARK);
                }
            }
            size += char_count(&line) + 1;
            if size > FINDINGS_MAX_CHARS {
                break;
            }
            kept.push(line);
        }
        if self.findings.is_empty() {
            return String::new();
        }
        let left_out = self.findings.len() - kept.len();
        let mut text = FINDINGS_HEADING.to_string();
        if left_out > 0 {
            text.push_str(&format!("\n({left_out} older findings left out)"));
        }
        for line in kept.iter().rev() {
            text.push('\n');
            text.push_str(line);
        }
        text
    }

    /// Notes that the message went out.
    pub fn delivered(&mut self) {
        self.pending = None;
        self.note_pending = false;
    }

    /// Whether a compaction rewrote the conversation and the model has not
    /// been told since.
    pub fn due(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether what is due follows a summary: only then the whole map goes.
    pub fn summary_due(&self) -> bool {
        self.pending == Some(Pending::Summary)
    }

    /// The message to deliver now, or `None` when none is due or there is
    /// nothing to say. After a prune alone it is the short one: what still
    /// stands and what does not. An older one is out of date by then, so every
    /// batch is told.
    pub fn delivery(&self) -> Option<String> {
        match self.pending? {
            Pending::Summary => self.render(true).map(|rendered| rendered.text),
            Pending::Prune => {
                let text = self.ledger.message(|path| self.shown(path))?;
                let mut message = format!("{NOTEBOOK_HEAD}\n\n{text}");
                // A note was written before this prune (2026-12-27): its
                // lines follow the message. Without the flag the message
                // keeps its bytes.
                if self.note_pending {
                    let findings = self.findings_text(true);
                    if !findings.is_empty() {
                        message.push_str("\n\n");
                        message.push_str(&findings);
                    }
                }
                Some(message)
            }
        }
    }

    /// The ledger the compactor chooses by.
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// The steps since the last prune batch.
    pub fn steps_since_prune(&self) -> Option<u64> {
        self.last_prune.map(|step| self.step - step)
    }

    /// One successful call: which file, which lines.
    fn observe(&mut self, name: &str, arguments: &str, text: &str) {
        let Ok(args) = serde_json::from_str::<Value>(arguments) else {
            return;
        };
        let file_path = args.get("file_path").and_then(Value::as_str);
        match name {
            "read" => {
                let Some(path) = text
                    .strip_prefix("<path>")
                    .and_then(|rest| rest.split_once("</path>"))
                    .map(|(path, _)| PathBuf::from(path))
                else {
                    return;
                };
                let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(1) as usize;
                let last = read_footer_last(text).unwrap_or(0);
                self.use_file(path, Some(Seen::Lines(offset, last)));
            }
            "edit" => {
                if let Some(path) = file_path {
                    let path = self.resolve(&self.cwd, path);
                    let old = args.get("old_string").and_then(Value::as_str);
                    self.ledger.edited(&path, Some(old.unwrap_or_default()));
                    let notes = self.use_file(path, None);
                    notes.edited = true;
                    if let Some(new) = args.get("new_string").and_then(Value::as_str) {
                        notes.use_place(Place::Edit(new.replace("\r\n", "\n")));
                    }
                }
            }
            "write" => {
                let content = args.get("content").and_then(Value::as_str);
                if let (Some(path), Some(content)) = (file_path, content) {
                    let path = self.resolve(&self.cwd, path);
                    self.ledger.edited(&path, None);
                    let notes = self.use_file(path, None);
                    notes.edited = true;
                    // The model wrote every line of it: older ranges are gone.
                    notes.last_lines = 0;
                    notes.ranges.clear();
                    notes.places.clear();
                    let lines = content.lines().count();
                    add_range(&mut notes.ranges, 1, lines);
                    notes.use_place(Place::Read(Seen::Lines(1, lines)));
                }
            }
            "bash" => {
                let background = args.get("run_in_background") == Some(&Value::Bool(true));
                let Some(command) = args.get("command").and_then(Value::as_str) else {
                    return;
                };
                if background || !bash_succeeded(text) {
                    return;
                }
                let mut base = self.cwd.clone();
                if let Some(dir) = args.get("workdir").and_then(Value::as_str) {
                    base = base.join(dir);
                }
                for read in bash_reads(command) {
                    let dir = match &read.dir {
                        Some(dir) => self.resolve(&base, dir),
                        None => base.clone(),
                    };
                    let path = self.resolve(&dir, &read.file);
                    self.use_file(path, Some(read.seen));
                }
            }
            _ => {}
        }
    }

    fn use_file(&mut self, path: PathBuf, seen: Option<Seen>) -> &mut FileNotes {
        self.uses += 1;
        let notes = self.files.entry(path).or_default();
        notes.order = self.uses;
        if let Some(seen) = seen {
            notes.use_place(Place::Read(seen));
        }
        match seen {
            Some(Seen::Lines(first, last)) => add_range(&mut notes.ranges, first, last),
            Some(Seen::Last(lines)) => notes.last_lines = notes.last_lines.max(lines),
            None => {}
        }
        notes
    }

    /// The real path of one argument: `~/` expanded, joined to `base`,
    /// symlinks resolved when the file is there.
    fn resolve(&self, base: &Path, path: &str) -> PathBuf {
        let joined = match path.strip_prefix("~/") {
            Some(rest) => Path::new(&self.home).join(rest),
            None => base.join(path),
        };
        if let Ok(real) = joined.canonicalize() {
            return real;
        }
        let mut out = PathBuf::new();
        for component in joined.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        out
    }

    /// The path as the model writes it: relative inside the session's folder.
    fn shown(&self, path: &Path) -> String {
        path.strip_prefix(&self.cwd)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    }

    /// Whether the map has this line of this file, for the replay's coverage.
    /// A `tail` does not count: its lines are not known without the file.
    pub fn covers(&self, path: &Path, line: usize) -> bool {
        self.files.get(path).is_some_and(|notes| {
            notes.ranges.iter().any(|(first, last)| (*first..=*last).contains(&line))
        })
    }

    /// The whole message, `None` when the notebook is empty. With `disk` off
    /// no file is opened: paths and ranges only, for a replay over old logs.
    ///
    /// Every file's path and ranges get their room before any symbol does, so
    /// a file with many symbols never pushes another file out. When even the
    /// paths do not fit, whole files are dropped from the end and counted.
    pub fn render(&self, disk: bool) -> Option<Rendered> {
        let mut files: Vec<(&PathBuf, &FileNotes)> = self.files.iter().collect();
        files.sort_by_key(|(_, notes)| (!notes.edited, std::cmp::Reverse(notes.order)));
        let mut lines: Vec<(PathBuf, String, String)> = Vec::new();
        for (path, notes) in files {
            let content = if disk {
                match load(path) {
                    Some(content) => Some(content),
                    None => continue,
                }
            } else {
                None
            };
            let ranges = notes.current_ranges(content.as_deref());
            let mut line = format!("- {}", self.shown(path));
            if notes.edited {
                line.push_str(" (edited)");
            }
            line.push_str(&ranges_text(&ranges, notes.last_lines, disk));
            let symbols = content
                .map(|content| symbols_text(path, &content, &ranges, &notes.places))
                .unwrap_or_default();
            lines.push((path.clone(), line, symbols));
        }
        let findings = self.findings_text(disk);
        if lines.is_empty() && findings.is_empty() {
            return None;
        }

        let mut text = NOTEBOOK_HEAD.to_string();
        if !findings.is_empty() {
            text.push_str("\n\n");
            text.push_str(&findings);
        }
        if !lines.is_empty() {
            text.push_str("\n\n");
            text.push_str(MAP_HEADING);
        }
        let mut room = NOTEBOOK_MAX_CHARS.saturating_sub(char_count(&text) + NOTE_ROOM);
        let mut kept = 0;
        for (_, line, _) in &lines {
            let size = char_count(line) + 1;
            if size > room {
                break;
            }
            room -= size;
            kept += 1;
        }
        let left_out = lines.len() - kept;
        lines.truncate(kept);
        for (_, line, symbols) in &lines {
            text.push('\n');
            text.push_str(line);
            let size = char_count(symbols) + 3;
            if !symbols.is_empty() && size <= room {
                room -= size;
                text.push_str("\n  ");
                text.push_str(symbols);
            }
        }
        if left_out > 0 {
            text.push_str(&format!("\n({left_out} more files left out, the least recent ones)"));
        }
        Some(Rendered {
            text,
            files: lines.into_iter().map(|(path, _, _)| path).collect(),
        })
    }
}

impl FileNotes {
    /// The same place used again only moves to the end.
    fn use_place(&mut self, place: Place) {
        self.places.retain(|old| *old != place);
        self.places.push(place);
    }

    /// The ranges against the file as it is now: `tail` resolved, everything
    /// cut at the last line. Without the content, as they were seen.
    fn current_ranges(&self, content: Option<&str>) -> Vec<(usize, usize)> {
        let Some(content) = content else {
            return self.ranges.clone();
        };
        let total = content.lines().count();
        let mut out = Vec::new();
        for (first, last) in &self.ranges {
            add_range(&mut out, *first, (*last).min(total));
        }
        if self.last_lines > 0 {
            add_range(&mut out, total.saturating_sub(self.last_lines) + 1, total);
        }
        out
    }
}

/// Adds `first..=last` to a sorted, merged list; an empty range adds nothing.
pub fn add_range(ranges: &mut Vec<(usize, usize)>, first: usize, last: usize) {
    if first == 0 || last < first {
        return;
    }
    ranges.push((first, last));
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (first, last) in ranges.drain(..) {
        match merged.last_mut() {
            Some(previous) if first <= previous.1.saturating_add(1) => {
                previous.1 = previous.1.max(last);
            }
            _ => merged.push((first, last)),
        }
    }
    *ranges = merged;
}

fn ranges_text(ranges: &[(usize, usize)], last_lines: usize, disk: bool) -> String {
    let mut parts: Vec<String> = ranges
        .iter()
        .map(|(first, last)| match *last {
            TO_END => format!("{first}-end"),
            last => format!("{first}-{last}"),
        })
        .collect();
    if !disk && last_lines > 0 {
        parts.push(format!("last {last_lines}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" lines {}", parts.join(", "))
    }
}

/// The offsets of the whole findings block: `open` at the `<findings>` that
/// the last `</findings>` follows, `None` when there is no whole block.
fn block_offsets(text: &str) -> Option<(usize, usize)> {
    let close = text.rfind(FINDINGS_CLOSE)?;
    let open = text[..close].rfind(FINDINGS_OPEN)?;
    Some((open, close))
}

/// The lines of the block between `open` and `close`: trimmed, non-empty.
fn block_lines(text: &str, open: usize, close: usize) -> Vec<String> {
    text[open + FINDINGS_OPEN.len()..close]
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect()
}

/// Splits a summary into the checkpoint text and the lines of its findings
/// block. `None` when there is no whole block, or nothing around it: the
/// summary is then used as it came.
pub fn split_findings(summary: &str) -> Option<(String, Vec<String>)> {
    let (open, close) = block_offsets(summary)?;
    let before = summary[..open].trim_end();
    let after = summary[close + FINDINGS_CLOSE.len()..].trim();
    let rest = match (before.is_empty(), after.is_empty()) {
        (true, true) => return None,
        (false, true) => before.to_string(),
        (true, false) => after.to_string(),
        (false, false) => format!("{before}\n\n{after}"),
    };
    let lines = block_lines(summary, open, close);
    Some((rest, lines))
}

/// The lines of the note's findings block, capped at [`NOTE_MAX_LINES`]. The
/// note is the block alone, so text outside it does not matter — unlike
/// [`split_findings`], an empty block around it is still the block. `None`
/// when there is no whole block.
pub fn split_note(text: &str) -> Option<Vec<String>> {
    let (open, close) = block_offsets(text)?;
    let mut lines = block_lines(text, open, close);
    lines.truncate(NOTE_MAX_LINES);
    Some(lines)
}

/// The hash of a file's bytes, `None` when it cannot be read or is too large.
/// FNV-1a: it lives in the log, so it must not change between builds, and it
/// only has to notice an edit.
fn file_hash(path: &Path) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    let hash = fs::read(path).ok()?.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    Some(format!("{hash:016x}"))
}

fn char_count(text: &str) -> usize {
    text.chars().count()
}

/// A text file of a reasonable size, or `None`.
fn load(path: &Path) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    let content = String::from_utf8(fs::read(path).ok()?).ok()?;
    (!content.contains('\0')).then_some(content)
}

/// The last line one `read` showed, from the footer
/// [`crate::read_output::render_read`] writes.
fn read_footer_last(text: &str) -> Option<usize> {
    let footer = text.strip_suffix("\n</content>")?.lines().next_back()?;
    if let Some(rest) = footer.strip_prefix("(End of file - total ") {
        return rest.split(' ').next()?.parse().ok();
    }
    let (_, rest) = footer.split_once("howing lines ")?;
    let (_, rest) = rest.split_once('-')?;
    let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    rest[..digits].parse().ok()
}

// ---------------------------------------------------------------------------
// Symbols
// ---------------------------------------------------------------------------

/// One landmark of a file: its current line and how it reads, as `fn load`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub line: usize,
    pub label: String,
}

/// The lines of the one occurrence of `new` in the file. `None` when there is
/// none or more than one: the place is not guessed.
fn locate_edit(content: &str, new: &str) -> Option<(usize, usize)> {
    if new.trim().is_empty() {
        return None;
    }
    let start = content.find(new)?;
    // From the next character on, so an overlapping copy counts too.
    let next = start + content[start..].chars().next()?.len_utf8();
    if content[next..].contains(new) {
        return None;
    }
    let first = content[..start].matches('\n').count() + 1;
    Some((first, first + new.lines().count() - 1))
}

/// The landmarks of the places the session used, as one line of text.
///
/// They are chosen from the most recent place back until the room is full,
/// and printed in line order. Edits come before every read, the last edit
/// first; an edit also brings the landmark it sits under, since most edits are
/// inside a function and hold no definition of their own.
fn symbols_text(
    path: &Path,
    content: &str,
    ranges: &[(usize, usize)],
    places: &[Place],
) -> String {
    let content = content.replace("\r\n", "\n");
    let total = content.lines().count();
    let all = symbols(path, &content);
    if all.is_empty() {
        return String::new();
    }
    let edits = places.iter().rev().filter_map(|place| match place {
        Place::Edit(new) => {
            let (first, last) = locate_edit(&content, new)?;
            let above = all.iter().rev().find(|symbol| symbol.line <= first);
            Some((above.map_or(first, |symbol| symbol.line), first, last))
        }
        Place::Read(_) => None,
    });
    let reads = places.iter().rev().filter_map(|place| match place {
        Place::Read(Seen::Lines(first, last)) => Some((*first, *first, *last)),
        Place::Read(Seen::Last(lines)) => {
            let first = total.saturating_sub(*lines) + 1;
            Some((first, first, total))
        }
        Place::Edit(_) => None,
    });
    let used: Vec<(usize, usize, usize)> = edits.chain(reads).collect();

    let part = |symbol: &Symbol| format!("{} {}", symbol.line, symbol.label);
    let mut chosen = vec![false; all.len()];
    let mut size = 0;
    'places: for (above, first, last) in &used {
        for (symbol, chosen) in all.iter().zip(&mut chosen) {
            let inside = symbol.line == *above || (*first..=*last).contains(&symbol.line);
            if !inside || *chosen {
                continue;
            }
            let part_size = char_count(&part(symbol)) + 2;
            if size + part_size > FILE_SYMBOL_CHARS {
                break 'places;
            }
            size += part_size;
            *chosen = true;
        }
    }
    let parts: Vec<String> = all
        .iter()
        .zip(&chosen)
        .filter(|(_, chosen)| **chosen)
        .map(|(symbol, _)| part(symbol))
        .collect();
    let mut out = parts.join(", ");
    let left_out = all
        .iter()
        .zip(&chosen)
        .filter(|(symbol, chosen)| {
            let seen = |(first, last): &(usize, usize)| (*first..=*last).contains(&symbol.line);
            !**chosen && ranges.iter().any(seen)
        })
        .count();
    if left_out > 0 {
        out.push_str(&format!(" (+{left_out} more)"));
    }
    out
}

/// A line scanner, not a parser: what looks like a definition at the start of
/// a line is one. Other languages have no symbols.
pub fn symbols(path: &Path, content: &str) -> Vec<Symbol> {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("rs") => rust_symbols(content),
        Some("py") => python_symbols(content),
        Some("md") => markdown_symbols(content),
        _ => Vec::new(),
    }
}

/// The identifier `text` starts with, empty when it starts with none.
pub(crate) fn identifier(text: &str) -> &str {
    let end = text
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(text.len());
    &text[..end]
}

pub(crate) fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn rust_symbols(content: &str) -> Vec<Symbol> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let Some(label) = rust_label(line.trim_start()) else {
            continue;
        };
        let is_function = label.starts_with("fn ");
        out.push(Symbol { line: index + 1, label });
        if !is_function {
            continue;
        }
        let indent = indent_of(line);
        let (head, end) = function_lines(&lines, index);
        if end - index < LONG_FUNCTION_LINES {
            continue;
        }
        for (offset, line) in lines[head + 1..end].iter().enumerate() {
            if indent_of(line) != indent + 4 {
                continue;
            }
            let Some(rest) = line.trim_start().strip_prefix("let ") else {
                continue;
            };
            let rest = rest.strip_prefix("mut ").unwrap_or(rest);
            let name = identifier(rest);
            let after = rest[name.len()..].trim_start();
            if !name.is_empty() && (after.starts_with('=') || after.starts_with(':')) {
                out.push(Symbol {
                    line: head + 2 + offset,
                    label: format!("let {name}"),
                });
            }
        }
    }
    out.sort_by_key(|symbol| symbol.line);
    // A function inside a long one: its lines were listed by both.
    out.dedup_by_key(|symbol| symbol.line);
    out
}

/// The last line of the signature that starts at `first`, and the last line of
/// its body: the first closing brace in its own column, or the end of the
/// lines. Without a body (`fn x();`), or with one on the signature's own last
/// line, the two are the same.
pub(crate) fn function_lines(lines: &[&str], first: usize) -> (usize, usize) {
    let end = lines.len() - 1;
    let ends = |line: &&str| line.contains('{') || line.trim_end().ends_with(';');
    let head = lines[first..].iter().position(ends).map_or(end, |offset| first + offset);
    if !lines[head].trim_end().ends_with('{') {
        return (head, head);
    }
    let indent = indent_of(lines[first]);
    let closes = |line: &&str| indent_of(line) == indent && line.trim_start().starts_with('}');
    (head, lines[head + 1..].iter().position(closes).map_or(end, |offset| head + 1 + offset))
}

/// The label of one line of Rust, when it opens a definition.
pub(crate) fn rust_label(line: &str) -> Option<String> {
    let mut rest = line;
    if let Some(after) = rest.strip_prefix("pub") {
        rest = match after.strip_prefix('(') {
            Some(scope) => scope.split_once(')')?.1.trim_start(),
            None => after.strip_prefix(' ')?,
        };
    }
    // `const fn` is a function, `const NAME` a constant.
    if let Some(after) = rest.strip_prefix("const ")
        && !["fn ", "unsafe ", "async ", "extern "].iter().any(|word| after.starts_with(word))
    {
        let name = identifier(after);
        return (!name.is_empty() && name != "_").then(|| format!("const {name}"));
    }
    for word in ["const ", "async ", "unsafe ", "extern \"C\" "] {
        rest = rest.strip_prefix(word).unwrap_or(rest);
    }
    if rest.starts_with("impl ") || rest.starts_with("impl<") {
        let head = rest.split(['{', ';']).next().unwrap_or(rest);
        let head = head.split(" where").next().unwrap_or(head);
        return Some(head.trim().to_string());
    }
    for word in ["fn", "struct", "enum", "trait", "mod"] {
        if let Some(after) = rest.strip_prefix(word).and_then(|after| after.strip_prefix(' ')) {
            let name = identifier(after);
            return (!name.is_empty()).then(|| format!("{word} {name}"));
        }
    }
    None
}

fn python_symbols(content: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (index, line) in content.lines().enumerate() {
        let line = line.trim_start();
        let line = line.strip_prefix("async ").unwrap_or(line);
        for word in ["def", "class"] {
            let Some(after) = line.strip_prefix(word).and_then(|after| after.strip_prefix(' '))
            else {
                continue;
            };
            let name = identifier(after);
            if !name.is_empty() {
                out.push(Symbol {
                    line: index + 1,
                    label: format!("{word} {name}"),
                });
            }
        }
    }
    out
}

fn markdown_symbols(content: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    let mut fenced = false;
    for (index, line) in content.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        let level = line.len() - line.trim_start_matches('#').len();
        if !fenced && (1..=6).contains(&level) && line[level..].starts_with(' ') {
            out.push(Symbol {
                line: index + 1,
                label: line.trim_end().to_string(),
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The simple bash reads
// ---------------------------------------------------------------------------

/// One file a bash command showed: the folder `cd` named before it, if any.
#[derive(Debug, PartialEq, Eq)]
pub struct BashRead {
    pub dir: Option<String>,
    pub file: String,
    pub seen: Seen,
}

/// Whether the result says the whole command ran and all its output is here.
fn bash_succeeded(text: &str) -> bool {
    let last = text.lines().next_back().unwrap_or("");
    let failed = ["[exit code: ", "[killed by signal: ", "[timed out after ", "[stopped: "]
        .iter()
        .any(|marker| last.starts_with(marker));
    !failed && !text.contains("[output truncated; full output: ")
}

/// Commands that only print, so what follows them is not affected.
const PRINTING: [&str; 9] =
    ["echo", "printf", "pwd", "true", "grep", "rg", "ls", "wc", "find"];
/// Of those, the ones that always succeed: `&&` after them always goes on.
const ALWAYS_SUCCEED: [&str; 5] = ["cd", "echo", "printf", "pwd", "true"];

pub(crate) struct Segment {
    pub(crate) words: Vec<String>,
    /// Joined to the one before by `&&`; otherwise by `;`, a new line, or
    /// nothing.
    pub(crate) and: bool,
    /// Joined to the one before by `|`: it reads the pipe, and what it
    /// prints is the pipeline's output.
    pub(crate) piped: bool,
    /// Its output does not reach the model as it is: a pipe or a redirect.
    pub(crate) diverted: bool,
    /// One of its words holds a glob character (`*`, `?` or `[`) outside
    /// quotes: the word keeps it as plain text. A character inside `'...'`
    /// or `"..."` does not mark the word, and `]` never does.
    pub(crate) glob: bool,
}

/// The files a command showed with `sed -n 'A,Bp'`, `cat`, `head` or `tail`,
/// alone or in a list with `cd` and commands that only print. Anything the
/// splitter does not know, or any glob, makes the whole answer empty.
pub fn bash_reads(command: &str) -> Vec<BashRead> {
    let Some(segments) = split_command(command) else {
        return Vec::new();
    };
    // A globbed word names no file the reader can show: nothing comes back,
    // exactly as when the split fails.
    if segments.iter().any(|segment| segment.glob) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut dir: Option<String> = None;
    // Whether this segment ran for sure, and succeeded for sure.
    let mut sure = true;
    for (index, segment) in segments.iter().enumerate() {
        // A later part of a pipeline: the reader saw it only as the pipe's
        // tail before, and it stays out of the reads.
        if segment.piped {
            continue;
        }
        // The command as a whole succeeded, so a run of `&&` up to the end
        // ran in full.
        let runs = !segment.and || sure || segments[index..].iter().all(|later| later.and);
        let name = segment.words[0].as_str();
        if name == "cd" {
            let [_, target] = segment.words.as_slice() else {
                return Vec::new();
            };
            if !runs || target == "-" {
                return Vec::new();
            }
            dir = Some(match dir {
                Some(dir) if !target.starts_with(['/', '~']) => format!("{dir}/{target}"),
                _ => target.clone(),
            });
        } else if matches!(name, "sed" | "cat" | "head" | "tail") {
            if runs && !segment.diverted {
                for (file, seen) in reader(&segment.words).unwrap_or_default() {
                    out.push(BashRead { dir: dir.clone(), file, seen });
                }
            }
            // An in-place edit is not a read, and `sed` can write.
            if name == "sed" && segment.words.get(1).is_none_or(|flag| flag != "-n") {
                return Vec::new();
            }
        } else if !PRINTING.contains(&name) {
            return Vec::new();
        }
        sure = runs && !segment.diverted && ALWAYS_SUCCEED.contains(&name);
    }
    out
}

/// The files and lines of one reading command, `None` for any other form.
fn reader(words: &[String]) -> Option<Vec<(String, Seen)>> {
    let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let is_file = |word: &str| !word.is_empty() && !word.starts_with('-');
    let mut out = Vec::new();
    match words[0].as_str() {
        "cat" => {
            let files = args.strip_prefix(&["-n"]).unwrap_or(&args);
            if files.is_empty() || !files.iter().all(|file| is_file(file)) {
                return None;
            }
            for file in files {
                out.push((file.to_string(), Seen::Lines(1, TO_END)));
            }
        }
        "sed" => {
            let ["-n", script, file] = args.as_slice() else {
                return None;
            };
            if !is_file(file) {
                return None;
            }
            for part in script.split(';') {
                let range = part.trim().strip_suffix('p')?;
                let (first, last) = range.split_once(',').unwrap_or((range, range));
                let first: usize = first.trim().parse().ok()?;
                let last = match last.trim() {
                    "$" => TO_END,
                    last => last.parse().ok()?,
                };
                out.push((file.to_string(), Seen::Lines(first, last)));
            }
        }
        name @ ("head" | "tail") => {
            let (count, file) = match args.as_slice() {
                [file] if is_file(file) => ("10", file),
                ["-n", count, file] if is_file(file) => (*count, file),
                [flag, file] if is_file(file) => {
                    let count = flag.strip_prefix("-n").or(flag.strip_prefix('-'))?;
                    (count, file)
                }
                _ => return None,
            };
            let from = count.strip_prefix('+');
            let digits = from.unwrap_or(count);
            if !digits.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let count: usize = digits.parse().ok()?;
            let seen = match (name, from) {
                ("head", None) => Seen::Lines(1, count),
                ("tail", None) => Seen::Last(count),
                ("tail", Some(_)) => Seen::Lines(count.max(1), TO_END),
                _ => return None,
            };
            out.push((file.to_string(), seen));
        }
        _ => return None,
    }
    Some(out)
}

/// Splits a command into its segments, or `None` when it holds anything but
/// plain words, quotes, `;`, `&&`, `|`, new lines and simple redirects.
pub(crate) fn split_command(command: &str) -> Option<Vec<Segment>> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    // One entry per word in `words`: whether it holds a glob character
    // outside quotes. The characters inside quotes leave no trace on the
    // words, so this must be tracked while scanning.
    let mut word_globs: Vec<bool> = Vec::new();
    let mut word: Option<String> = None;
    let mut word_glob = false;
    let (mut and, mut diverted, mut piped) = (false, false, false);
    let mut chars = command.trim().chars().peekable();
    loop {
        let next = chars.next();
        match next {
            None | Some(';' | '\n' | '|' | '&') => {
                if let Some(w) = word.take() {
                    words.push(w);
                    word_globs.push(word_glob);
                }
                word_glob = false;
                let double = next.is_some() && chars.peek() == next.as_ref();
                let is_pipe = next == Some('|');
                if (next == Some('&')) != double && next != Some('\n') {
                    // A lone `&`, `||`, or `;;`.
                    return None;
                }
                if words.is_empty() {
                    // A blank line between commands, or a dangling operator.
                    if next == Some('\n') && !and && !piped {
                        continue;
                    }
                    if next.is_none() && !and && !piped {
                        break;
                    }
                    return None;
                }
                let glob = word_globs.contains(&true);
                segments.push(Segment {
                    words: std::mem::take(&mut words),
                    and,
                    piped,
                    diverted: diverted || is_pipe,
                    glob,
                });
                words.clear();
                word_globs.clear();
                piped = is_pipe;
                diverted = false;
                if !is_pipe {
                    and = next == Some('&');
                }
                if next == Some('&') {
                    chars.next();
                }
                if next.is_none() {
                    break;
                }
            }
            Some(c) if c.is_whitespace() => {
                if let Some(w) = word.take() {
                    words.push(w);
                    word_globs.push(word_glob);
                }
                word_glob = false;
            }
            Some('\'') => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            Some('"') => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '$' | '`' => return None,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\' | '$' | '`') => word.push(c),
                            c => word.extend(['\\', c]),
                        },
                        c => word.push(c),
                    }
                }
            }
            Some('>') => {
                // `2>/dev/null` and `2>&1` leave stdout alone.
                let only_stderr = word.as_deref() == Some("2");
                if only_stderr {
                    word = None;
                }
                if let Some(w) = word.take() {
                    words.push(w);
                    word_globs.push(word_glob);
                }
                word_glob = false;
                while chars.peek().is_some_and(|c| *c == ' ' || *c == '>') {
                    chars.next();
                }
                let mut target = String::new();
                while let Some(c) = chars.next_if(|c| !c.is_whitespace() && !";|".contains(*c)) {
                    target.push(c);
                }
                if only_stderr && !matches!(target.as_str(), "/dev/null" | "&1") {
                    return None;
                }
                diverted |= !only_stderr;
            }
            Some('$' | '`' | '\\' | '(' | ')' | '{' | '}' | '<' | '#' | '!') => {
                return None;
            }
            Some(c) => {
                // Only a glob character outside quotes marks the word; the
                // quotes above leave it clean, and `]` stays a plain
                // character as it was before ea01a91.
                if matches!(c, '*' | '?' | '[') {
                    word_glob = true;
                }
                word.get_or_insert_default().push(c);
            }
        }
    }
    Some(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_merge_when_they_touch() {
        let mut ranges = Vec::new();
        for (first, last) in [(40, 60), (1, 10), (11, 20), (50, 70), (0, 5), (9, 3), (90, TO_END)] {
            add_range(&mut ranges, first, last);
        }
        assert_eq!(ranges, vec![(1, 20), (40, 70), (90, TO_END)]);
    }

    #[test]
    fn only_certain_bash_reads_count() {
        let reads = |command: &str| -> Vec<(String, Seen)> {
            bash_reads(command)
                .into_iter()
                .map(|read| match read.dir {
                    Some(dir) => (format!("{dir}/{}", read.file), read.seen),
                    None => (read.file, read.seen),
                })
                .collect()
        };
        let one = |file: &str, seen: Seen| vec![(file.to_string(), seen)];
        assert_eq!(reads("sed -n '5,9p' a.rs"), one("a.rs", Seen::Lines(5, 9)));
        assert_eq!(reads("cat -n a.rs 2>/dev/null"), one("a.rs", Seen::Lines(1, TO_END)));
        assert_eq!(reads("head -30 a.rs"), one("a.rs", Seen::Lines(1, 30)));
        assert_eq!(reads("tail -n +7 a.rs"), one("a.rs", Seen::Lines(7, TO_END)));
        assert_eq!(reads("tail -n 7 a.rs"), one("a.rs", Seen::Last(7)));
        // A glob character inside quotes leaves the word plain, so the read
        // still counts; the unquoted `cat *.rs` below stays empty.
        assert_eq!(reads("echo \"*.rs\"; cat a.rs"), one("a.rs", Seen::Lines(1, TO_END)));
        assert_eq!(
            reads("cd app && grep -n \"a\\|b\" x.rs | head -5; echo '--- $x'; sed -n 1,20p x.rs"),
            one("app/x.rs", Seen::Lines(1, 20))
        );
        for unsure in [
            "cat a.rs | head -5",
            "cat a.rs > b.rs",
            "cat $FILE",
            "cat *.rs",
            "head -5 src/*.rs",
            "cat <<EOF",
            "sed -i 's/a/b/' a.rs",
            "sed -n '/fn/p' a.rs",
            "cargo test && cat a.rs",
            "grep x y && cat a.rs; true",
            "for f in a b; do cat a.rs; done",
            "cat a.rs || cat b.rs",
            "cat a.rs &",
        ] {
            assert_eq!(reads(unsure), vec![], "{unsure}");
        }
    }

    #[test]
    fn the_findings_block_leaves_the_summary() {
        let split = |summary: &str| split_findings(summary);
        let (rest, lines) =
            split("# Done\n\n<findings>\n- `a.rs` `f`: x\n\n  OPEN: why?  \n</findings>\n").unwrap();
        assert_eq!(rest, "# Done");
        assert_eq!(lines, ["- `a.rs` `f`: x", "  OPEN: why?"]);
        for as_it_came in ["# Done", "# Done <findings> cut", "</findings> x <findings>", "<findings>\nx\n</findings>"] {
            assert!(split(as_it_came).is_none(), "{as_it_came}");
        }
    }

    #[test]
    fn a_read_result_says_which_lines_it_showed() {
        let text: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let last = |offset, limit| {
            let shown = crate::read_output::render_read("/f", "/f", &text, offset, limit);
            read_footer_last(&shown.expect("the read is valid"))
        };
        assert_eq!(last(Some(5), Some(10)), Some(14));
        assert_eq!(last(Some(5), None), Some(30));
    }
}
