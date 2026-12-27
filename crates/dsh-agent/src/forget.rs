//! What to forget at a prune (2026-12-24): the ledger of what stands whole in
//! the conversation, the use the model made of it, and the cards that take the
//! place of old reads.
//!
//! The ledger is part of the [`crate::notebook::Notebook`], so it is a fold of
//! the session's events and a resumed session holds the one the live session
//! held. It mirrors the conversation message by message, with the rules
//! [`crate::session_store::replay_log`] rebuilds it by, and so a
//! `compaction/prune` names its message by index alone.
//!
//! A read of a `.rs`, `.py` or `.md` file is split into its functions
//! ([`split`]). A function is in use when, after the read, the model wrote its
//! name or edited it, or when the read itself brought back lines that had been
//! forgotten (pinned). [`Ledger::choose`] lets go of what the target needs and
//! no more, in this order: older copies; then other files before the working
//! files (edited, or named by the user); inside each group what was never used,
//! oldest first, then what was used, least recently used first, pinned last.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use dsh_protocol::EventData;
use serde_json::Value;

use crate::compaction::{
    MASK_HEAD_CHARS, MASK_THRESHOLD_CHARS, PRUNE_HEAD_CHARS, PRUNE_TAIL_CHARS,
    PRUNE_THRESHOLD_CHARS, mask_text, prune_text,
};
use crate::json_string;
use crate::notebook::{NOTEBOOK_KIND, add_range, function_lines, identifier, indent_of, rust_label};
use crate::session_store::{assistant_parts, block_text};

/// 1-based, inclusive.
pub type Lines = (usize, usize);

/// A name counts as used from this many characters on.
const NAME_CHARS: usize = 4;
/// A constant over this many characters shows only its first line on a card.
const CONSTANT_CHARS: usize = 300;
/// The characters of one signature line on a card.
const SIGNATURE_LINE_CHARS: usize = 200;
/// The size limit of the message after a prune without a summary.
pub const PRUNE_MESSAGE_MAX_CHARS: usize = 2_000;
/// The characters of used lines a whole prune may add (2026-12-27): the room
/// [`Ledger::choose`] adds to `need` for [`CardKind::UsedLines`], so both
/// kinds leave a context of about the same size.
const USED_LINES_CHARS: usize = 9_000;
/// The percent of what one read lets go that its used lines may take
/// (2026-12-27).
const USED_LINE_SHARE: usize = 15;
/// A name that serves a used line is a word of this many characters or more
/// (2026-12-27).
const USED_NAME_CHARS: usize = 5;
/// Words that never serve as a name (2026-12-27): the keywords of the code
/// and the common words of a tool result.
const NO_NAMES: &[&str] = &[
    "return", "match", "struct", "const", "static", "trait", "async", "await", "Option", "String",
    "Result", "false", "super", "crate", "where", "while", "break", "continue", "usize",
    "assert_eq", "assert", "unwrap", "expect", "clone", "default", "border", "string", "value",
    "lines", "state", "error", "print",
];

/// How one result stands in the conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Whole,
    /// Trimmed or masked: no line of it counts as whole.
    Cut,
    /// A card, with the lines that stand whole on it.
    Card(Vec<Lines>),
}

/// The file lines one `read` returned.
#[derive(Debug, Clone)]
struct Read {
    path: PathBuf,
    range: Lines,
    /// The numbered lines as the tool returned them, kept only for a result
    /// that can become a card.
    text: String,
    /// The lines that had been forgotten when this read brought them back.
    pins: Vec<Lines>,
    /// The places edited after the read, with the order of the edit.
    edits: Vec<(Lines, u64)>,
}

#[derive(Debug, Clone)]
struct Note {
    call_id: String,
    /// Tool name and arguments: the same call again makes this copy old.
    call: (String, String),
    order: u64,
    state: State,
    read: Option<Read>,
}

impl Note {
    fn standing(&self) -> Vec<Lines> {
        match (&self.state, &self.read) {
            (State::Whole, Some(read)) => vec![read.range],
            (State::Card(kept), _) => kept.clone(),
            _ => Vec::new(),
        }
    }
}

/// See the module's text.
#[derive(Debug, Clone, Default)]
pub struct Ledger {
    order: u64,
    /// One entry per message of the conversation; only tool results have one.
    slots: Vec<Option<Note>>,
    /// One entry per message of the conversation, standing where [`Ledger::slots`]
    /// does: what a user message is, and whether a prune replaced it already
    /// (the 2026-12-25 audit), so a prune knows which engine messages a newer
    /// one replaces and never rewrites one twice.
    users: Vec<UserState>,
    calls: HashMap<String, (String, String)>,
    /// The fold of applied edits (2026-12-26): by call id, the file path of
    /// every `edit` or `write` call whose tool result came back without an
    /// error. A call id in this map is one the fold may take away.
    applied: HashMap<String, String>,
    /// The order of the last message in which the model wrote each word.
    words: HashMap<String, u64>,
    /// What the user typed.
    asked: String,
    edited: HashMap<PathBuf, u64>,
    /// The lines of each file that were forgotten and not read since.
    gone: HashMap<PathBuf, Vec<Lines>>,
    shortened_thoughts: usize,
}

/// What one message is for [`Ledger::replaceable`], and whether a prune
/// replaced it already.
#[derive(Debug, Clone, Copy, Default)]
struct UserState {
    kind: Kind,
    replaced: bool,
}

/// The kind of a user message, from the logged event's `source.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    /// A message the user typed, or anything else that is not an engine note.
    #[default]
    Typed,
    /// The session notebook, delivered by the harness.
    Notebook,
    /// The task-list reminder, injected by the harness.
    Reminder,
}

/// One old tool result the plan may rewrite: its message index, its content
/// as it stands and its call id.
pub struct Candidate {
    pub index: usize,
    pub call_id: String,
    pub content: String,
}

/// What becomes of one result.
#[derive(Debug, PartialEq, Eq)]
pub enum Rewrite {
    /// Today's trim or mask, by size.
    Cut,
    Card { content: String, kept: Vec<Lines> },
}

/// The kind of card a prune writes (2026-12-27): today's signatures alone,
/// or the signatures plus the lines that served — the lines of the units let
/// go that hold a name the model wrote after the read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CardKind {
    /// Only the signatures of the units that go.
    #[default]
    Signatures,
    /// The signatures plus the lines that served, with their line numbers.
    UsedLines,
}

/// The answer of [`Ledger::choose`].
#[derive(Default)]
pub struct Choice {
    pub rewrites: Vec<(usize, Rewrite)>,
    /// Functions in use that had to go, and how many of them were pinned.
    pub used_let_go: usize,
    pub pinned_let_go: usize,
    /// The used lines the cards show beyond the signatures (2026-12-27): how
    /// many lines and characters, for the batch log. Zero with
    /// [`CardKind::Signatures`].
    pub used_lines: usize,
    pub used_chars: usize,
}

impl Ledger {
    pub fn fold(&mut self, data: &EventData) {
        match data {
            EventData::UserMessage(message) => {
                let kind = message.source.get("kind").and_then(Value::as_str);
                if matches!(kind, Some("user") | None) {
                    self.asked.push_str(&block_text(&message.content));
                    self.asked.push('\n');
                }
                self.users.push(UserState {
                    kind: match kind {
                        Some(NOTEBOOK_KIND) => Kind::Notebook,
                        Some(REMINDER_KIND) => Kind::Reminder,
                        _ => Kind::Typed,
                    },
                    replaced: false,
                });
                self.slots.push(None);
            }
            EventData::AssistantMessage(message) => {
                self.order += 1;
                let (content, reasoning, calls) = assistant_parts(&message.message);
                let texts = [Some(&reasoning), content.as_ref()].into_iter().flatten();
                for text in texts.chain(calls.iter().map(|call| &call.arguments)) {
                    for word in words(text) {
                        self.words.insert(word.to_string(), self.order);
                    }
                }
                if message.interrupted == Some(true) || content.is_some() || !calls.is_empty() {
                    self.users.push(UserState::default());
                    self.slots.push(None);
                }
            }
            EventData::ToolCall(call) => {
                self.calls
                    .insert(call.call_id.clone(), (call.name.clone(), call.arguments.clone()));
            }
            EventData::ToolResult(result) => {
                self.order += 1;
                let source = result.message.get("source");
                let call_id = source
                    .and_then(|source| source.get("callId"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let call = self.calls.remove(call_id).unwrap_or_default();
                let failed = result.message.get("isError").and_then(Value::as_bool) == Some(true);
                // The fold of applied edits (2026-12-26): learn, by call id,
                // every `edit` or `write` call that applied, with the file it
                // changed. A failed edit is never learned, so the fold never
                // takes it away.
                if !failed
                    && matches!(call.0.as_str(), "edit" | "write")
                    && let Some(path) = file_argument(&call.1)
                {
                    self.applied.insert(call_id.to_string(), path);
                }
                let read = if call.0 == "read" && !failed {
                    let text = block_text(result.message.get("content").unwrap_or(&Value::Null));
                    self.read(&text)
                } else {
                    None
                };
                self.users.push(UserState::default());
                self.slots.push(Some(Note {
                    call_id: call_id.to_string(),
                    call,
                    order: self.order,
                    state: State::Whole,
                    read,
                }));
            }
            EventData::CompactionPrune(prune) => {
                let index = prune.shadowed_range.get("start").and_then(Value::as_u64);
                let mode = prune.extra.get("mode").and_then(Value::as_str).unwrap_or("trim");
                if mode == THINKING_MODE {
                    self.shortened_thoughts += 1;
                    return;
                }
                if mode == NOTES_MODE {
                    // An engine message a newer one replaces: one short line
                    // now, and never rewritten twice (the 2026-12-25 audit).
                    if let Some(state) =
                        index.and_then(|index| self.users.get_mut(index as usize))
                    {
                        state.replaced = true;
                    }
                    return;
                }
                if mode == APPLIED_MODE {
                    // The fold of applied edits (2026-12-26): the range of old
                    // edit and write calls leaves the context and one user note
                    // takes its place. The ledger keeps its two vectors parallel
                    // to the conversation, and the note is not a message the
                    // user typed, so it never reaches `asked`.
                    let (Some(start), Some(end)) = (
                        prune.shadowed_range.get("start").and_then(Value::as_u64),
                        prune.shadowed_range.get("end").and_then(Value::as_u64),
                    ) else {
                        return;
                    };
                    let (start, end) = (start as usize, end as usize);
                    if start > end || end >= self.slots.len() {
                        return;
                    }
                    self.users.splice(start..=end, [UserState::default()]);
                    self.slots.splice(start..=end, [None]);
                    return;
                }
                let slot = index.and_then(|index| self.slots.get_mut(index as usize));
                let Some(Some(note)) = slot else { return };
                let before = note.standing();
                note.state = match mode {
                    CARD_MODE => State::Card(lines_of(prune.extra.get("kept"))),
                    _ => State::Cut,
                };
                if let Some(read) = &note.read {
                    let lost = subtract(&before, &note.standing());
                    add_all(self.gone.entry(read.path.clone()).or_default(), &lost);
                }
            }
            EventData::CompactionSummary(summary) => {
                let bound = |key: &str| summary.shadowed_range.get(key).and_then(Value::as_u64);
                let (Some(start), Some(end)) = (bound("start"), bound("end")) else { return };
                let (start, end) = (start as usize, end as usize);
                if start > end || end >= self.slots.len() {
                    return;
                }
                self.shortened_thoughts = 0;
                // The checkpoint replaces the range: one user message of its
                // own, never an engine note (the 2026-12-25 audit).
                self.users.splice(start..=end, [UserState::default()]);
                for note in self.slots.splice(start..=end, [None]).flatten() {
                    if let Some(read) = &note.read {
                        add_all(self.gone.entry(read.path.clone()).or_default(), &note.standing());
                    }
                }
            }
            _ => {}
        }
    }

    /// The name of the message at `index` in the conversation — the context
    /// detail weighs its tool results by it. A read is named by its path;
    /// any other result by its call: the `file_path` argument when there is
    /// one, a `bash` command's first line cut to 80 characters, else the
    /// tool name. `None` when the message is not a tool result.
    pub fn label(&self, index: usize) -> Option<String> {
        let note = self.slots.get(index)?.as_ref()?;
        if let Some(read) = &note.read {
            return Some(read.path.to_string_lossy().into_owned());
        }
        let (name, arguments) = &note.call;
        if name.is_empty() {
            return None;
        }
        if let Ok(Value::Object(args)) = serde_json::from_str::<Value>(arguments) {
            if let Some(path) = args.get("file_path").and_then(Value::as_str) {
                return Some(path.to_string());
            }
            if name == "bash"
                && let Some(command) = args.get("command").and_then(Value::as_str)
            {
                let first: String = command
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(80)
                    .collect();
                if !first.is_empty() {
                    return Some(first);
                }
            }
        }
        Some(name.clone())
    }

    /// The file an `edit` or `write` call applied at the message `index`,
    /// with the tool's name, when the call succeeded (the fold of applied
    /// edits, 2026-12-26). `None` when the message is not a tool result, or
    /// the call it carries was not an `edit` or `write` that applied.
    pub fn applied(&self, index: usize) -> Option<(&str, &str)> {
        let note = self.slots.get(index)?.as_ref()?;
        let path = self.applied.get(&note.call_id)?;
        Some((path, &note.call.0))
    }

    /// One successful `read`, with the lines it brought back.
    fn read(&mut self, text: &str) -> Option<Read> {
        let (path, rest) = text.strip_prefix("<path>")?.split_once("</path>")?;
        let path = PathBuf::from(path);
        let (_, body) = rest.split_once("<content>\n")?;
        let mut range: Option<Lines> = None;
        let mut size = 0;
        for line in body.split('\n') {
            let number = line.split_once(": ").and_then(|(number, _)| number.parse().ok());
            range = match (number, range) {
                (Some(number), None) => Some((number, number)),
                (Some(number), Some((first, last))) if number == last + 1 => Some((first, number)),
                _ => break,
            };
            size += line.len() + 1;
        }
        let range = range?;
        let gone = self.gone.entry(path.clone()).or_default();
        let back = intersect(gone, range);
        *gone = subtract(gone, &[range]);
        // Another copy may still stand: those lines were not missing.
        let pins = subtract(&back, &standing(&self.slots, &path));
        let cards = text.chars().count() > MASK_THRESHOLD_CHARS && language(&path).is_some();
        let text = if cards { body[..size.min(body.len())].trim_end_matches('\n') } else { "" };
        Some(Read { path, range, text: text.to_string(), pins, edits: Vec::new() })
    }

    /// One successful `edit` (with its `old_string`) or `write` (without). The
    /// copies above are of the old text: what was edited is in use, and no
    /// longer pinned.
    pub fn edited(&mut self, path: &Path, old: Option<&str>) {
        self.edited.insert(path.to_path_buf(), self.order);
        let order = self.order;
        for read in self.slots.iter_mut().flatten().filter_map(|note| note.read.as_mut()) {
            if read.path != path {
                continue;
            }
            let place = match old {
                Some(old) => find_lines(read, old),
                None => Some(read.range),
            };
            if let Some(place) = place {
                read.pins = subtract(&read.pins, &[place]);
                if old.is_some() {
                    read.edits.push((place, order));
                }
            }
        }
    }

    /// Whether the user named the file or the session changed it.
    fn working(&self, path: &Path) -> bool {
        let name = path.file_name().map(|name| name.to_string_lossy());
        self.edited.contains_key(path) || name.is_some_and(|name| self.asked.contains(&*name))
    }

    /// The engine messages a prune replaces first (the 2026-12-25 audit):
    /// every notebook delivery and task-list reminder between `opening` and
    /// `tail_start` but the newest of its kind in the whole conversation, and
    /// none a prune replaced already. The kind of each message comes from the
    /// logged events, so a message the user typed is never among them. Oldest
    /// first.
    pub fn replaceable(&self, opening: usize, tail_start: usize) -> Vec<usize> {
        // The newest message of each kind, wherever it sits in the conversation.
        let newest = |kind: Kind| self.users.iter().rposition(|state| state.kind == kind);
        let newest_notebook = newest(Kind::Notebook);
        let newest_reminder = newest(Kind::Reminder);
        (opening..tail_start.min(self.users.len()))
            .filter(|index| {
                let state = self.users[*index];
                !state.replaced
                    && match state.kind {
                        Kind::Notebook => newest_notebook != Some(*index),
                        Kind::Reminder => newest_reminder != Some(*index),
                        Kind::Typed => false,
                    }
            })
            .collect()
    }

    /// What to rewrite among `old`, oldest first, to free `need` bytes of the
    /// request. It stops as soon as they are free. With [`CardKind::UsedLines`]
    /// and a need above zero, the room the used lines may take is added to
    /// `need` before anything else, so both kinds leave a context of about the
    /// same size; the used lines are picked once the choice is made, before
    /// the cards are written.
    pub fn choose(&self, old: Vec<Candidate>, need: f64, kind: CardKind) -> Choice {
        let mut choice = Choice::default();
        let mut works: Vec<Work> = old.into_iter().filter_map(|old| self.work(old)).collect();
        let mut need = need;
        if kind == CardKind::UsedLines && need > 0.0 {
            need += USED_LINES_CHARS as f64;
        }

        // Older copies: every line, or the same call, is there again below.
        let mut newer: HashMap<&Path, Vec<Lines>> = HashMap::new();
        let mut calls: HashSet<&(String, String)> = HashSet::new();
        let mut copies: HashMap<usize, Vec<Lines>> = HashMap::new();
        let mut again: HashSet<usize> = HashSet::new();
        for (index, note) in self.slots.iter().enumerate().rev() {
            let Some(note) = note else { continue };
            if let Some(read) = &note.read {
                let below = newer.entry(&read.path).or_default();
                copies.insert(index, below.clone());
                add_all(below, &note.standing());
            } else if !note.call.0.is_empty() && !calls.insert(&note.call) {
                again.insert(index);
            }
        }
        for work in &mut works {
            if need <= 0.0 {
                break;
            }
            let below = copies.get(&work.index).map_or(&[][..], Vec::as_slice);
            let copied = |range: Lines| subtract(&[range], below).is_empty();
            if work.units.is_empty() {
                let whole = work.read.map(|read| copied(read.range));
                if whole.unwrap_or(again.contains(&work.index)) {
                    need -= work.cut();
                }
                continue;
            }
            let before = work.freed();
            for unit in &mut work.units {
                unit.kept &= !copied(unit.lines);
            }
            need -= work.freed() - before;
        }

        for working in [false, true] {
            // (pinned, last use, work, unit): what goes last, in its order.
            let mut used: Vec<(bool, u64, usize, Option<usize>)> = Vec::new();
            for (at, work) in works.iter_mut().enumerate() {
                if need <= 0.0 {
                    return self.write_cards(works, choice, kind);
                }
                if work.is_cut || work.read.is_some_and(|read| self.working(&read.path)) != working {
                    continue;
                }
                if work.units.is_empty() {
                    match work.read {
                        Some(read) if !read.pins.is_empty() => used.push((true, work.order, at, None)),
                        _ => need -= work.cut(),
                    }
                    continue;
                }
                let before = work.freed();
                let read = work.read.expect("only a read has units");
                for (number, unit) in work.units.iter_mut().enumerate().filter(|(_, unit)| unit.kept) {
                    match self.last_use(read, work.order, unit) {
                        Some((pinned, last)) => used.push((pinned, last, at, Some(number))),
                        None => unit.kept = false,
                    }
                }
                need -= work.freed() - before;
            }
            used.sort_unstable();
            for (pinned, _, at, unit) in used {
                if need <= 0.0 {
                    return self.write_cards(works, choice, kind);
                }
                let work = &mut works[at];
                match unit {
                    Some(unit) => {
                        let before = work.freed();
                        work.units[unit].kept = false;
                        need -= work.freed() - before;
                    }
                    None => need -= work.cut(),
                }
                choice.used_let_go += 1;
                choice.pinned_let_go += usize::from(pinned);
            }
        }
        self.write_cards(works, choice, kind)
    }

    /// The cards of the choice: with [`CardKind::UsedLines`] the used lines
    /// are picked first — the choice is made, the cards not yet written — and
    /// [`finish`] writes them with the kind's texts.
    fn write_cards(&self, works: Vec<Work>, choice: Choice, kind: CardKind) -> Choice {
        let mut works = works;
        let mut choice = choice;
        if kind == CardKind::UsedLines {
            let (used_lines, used_chars) = self.pick_used_lines(&mut works);
            choice.used_lines = used_lines;
            choice.used_chars = used_chars;
        }
        finish(works, choice, kind)
    }

    /// The lines that served (2026-12-27): of the results that become a card,
    /// the lines of the units let go that hold a name the model wrote after
    /// the read. A name is a word of [`words`] with [`USED_NAME_CHARS`]
    /// characters or more that stands on at most two lines of the read and is
    /// none of [`NO_NAMES`]; the last use of a line is the newest order
    /// [`Ledger::words`] has for its names, and it must be newer than the
    /// read. The lines of all the cards go together, newest use first, and a
    /// line that would pass the room of its own card — [`USED_LINE_SHARE`]
    /// percent of what the read lets go — or of the whole prune
    /// ([`USED_LINES_CHARS`] characters) is left out. Returns how many lines
    /// and characters the cards show.
    fn pick_used_lines(&self, works: &mut [Work]) -> (usize, usize) {
        // (the order of the last use, the work, the line offset in the read,
        // the characters of the line on the card) of every line that served.
        let mut served: Vec<(u64, usize, usize, usize)> = Vec::new();
        for (at, work) in works.iter().enumerate() {
            if work.is_cut || work.freed() <= 0.0 {
                continue; // only the results that become a card
            }
            let Some(read) = work.read else { continue };
            let lines: Vec<&str> = read.text.split('\n').collect();
            // How many lines of the read each name stands on: the names of a
            // line count once, however many times it writes them.
            let mut stands: HashMap<&str, usize> = HashMap::new();
            for line in &lines {
                for name in names(bare(line)).collect::<HashSet<_>>() {
                    *stands.entry(name).or_default() += 1;
                }
            }
            for unit in &work.units {
                if unit.kept {
                    continue; // only the units that are let go
                }
                let span = (unit.lines.0 - read.range.0)..=(unit.lines.1 - read.range.0);
                for offset in span {
                    if unit.signature.is_some_and(|(first, last)| (first..=last).contains(&offset)) {
                        continue; // the signature already shows it
                    }
                    let line = lines[offset];
                    let last = names(bare(line))
                        .filter(|name| stands.get(name).is_none_or(|count| *count <= 2))
                        .filter_map(|name| self.words.get(name).copied())
                        .max();
                    let Some(last) = last else { continue };
                    if last <= work.order {
                        continue; // not newer than the read
                    }
                    served.push((last, at, offset, json_string(&short_line(line)).len()));
                }
            }
        }
        // Newest use first; equal uses keep the file order of the cards.
        served.sort_by_key(|(last, _, _, _)| std::cmp::Reverse(*last));
        let mut per_card: HashMap<usize, usize> = HashMap::new();
        let (mut lines, mut total) = (0, 0);
        for (_, at, offset, chars) in served {
            if total + chars > USED_LINES_CHARS {
                continue;
            }
            let shown = per_card.get(&at).copied().unwrap_or(0);
            if (shown + chars) * 100 > works[at].lets_go() * USED_LINE_SHARE {
                continue;
            }
            per_card.insert(at, shown + chars);
            total += chars;
            lines += 1;
            works[at].used.push(offset);
        }
        (lines, total)
    }

    /// The last use of a function after its read, and whether it is pinned.
    fn last_use(&self, read: &Read, order: u64, unit: &UnitWork) -> Option<(bool, u64)> {
        let named = unit.name.as_ref().and_then(|name| self.words.get(name)).copied();
        let edits = read.edits.iter().filter(|(place, _)| touch(*place, unit.lines));
        let pinned = read.pins.iter().any(|pin| touch(*pin, unit.lines));
        named
            .into_iter()
            .chain(edits.map(|(_, order)| *order))
            .filter(|used| *used > order)
            .chain(pinned.then_some(order))
            .max()
            .map(|last| (pinned, last))
    }

    /// What the choice needs to know of one candidate; `None` when there is
    /// nothing left to take from it.
    fn work(&self, old: Candidate) -> Option<Work<'_>> {
        let note = self.slots.get(old.index)?.as_ref()?;
        if note.call_id != old.call_id || note.state == State::Cut {
            return None;
        }
        if note.state == State::Whole && old.content.chars().count() <= MASK_THRESHOLD_CHARS {
            return None;
        }
        let mut units = Vec::new();
        if let Some(read) = note.read.as_ref().filter(|read| !read.text.is_empty()) {
            let lines: Vec<&str> = read.text.split('\n').collect();
            let standing = note.standing();
            for unit in split(&read.path, &read.text) {
                let size = |(first, last): (usize, usize)| -> usize {
                    lines[first..=last].iter().map(|line| json_string(line).len()).sum()
                };
                let shown = unit.signature.map_or(0, |(first, last)| {
                    lines[first..=last].iter().map(|line| json_string(&short_line(line)).len()).sum()
                });
                let range = (read.range.0 + unit.first, read.range.0 + unit.last);
                units.push(UnitWork {
                    lines: range,
                    whole: size((unit.first, unit.last)),
                    shown,
                    kept: subtract(&[range], &standing).is_empty(),
                    name: unit.name,
                    signature: unit.signature,
                });
            }
        }
        Some(Work {
            index: old.index,
            now: json_string(&old.content).len(),
            content: old.content,
            order: note.order,
            read: note.read.as_ref(),
            units,
            is_cut: false,
            used: Vec::new(),
        })
    }

    /// The message after a prune without a summary: what still stands whole,
    /// what does not any more. `None` when nothing was rewritten.
    pub fn message(&self, shown: impl Fn(&Path) -> String) -> Option<String> {
        let mut files: Vec<(&Path, u64)> = Vec::new();
        let mut other_cuts = 0;
        for note in self.slots.iter().flatten() {
            match &note.read {
                Some(read) => match files.iter_mut().find(|(path, _)| *path == read.path) {
                    Some((_, order)) => *order = note.order,
                    None => files.push((&read.path, note.order)),
                },
                None => other_cuts += usize::from(note.state == State::Cut),
            }
        }
        files.sort_by_key(|(path, order)| (!self.working(path), std::cmp::Reverse(*order)));
        let (mut whole, mut gone) = (Vec::new(), Vec::new());
        for (path, last_read) in files {
            let stands = standing(&self.slots, path);
            let mut seen = Vec::new();
            for read in self.slots.iter().flatten().filter_map(|note| note.read.as_ref()) {
                if read.path == path {
                    add_range(&mut seen, read.range.0, read.range.1);
                }
            }
            let left = subtract(&seen, &stands);
            let name = shown(path);
            let changed = self.edited.get(path).is_some_and(|edit| *edit > last_read);
            if !stands.is_empty() {
                let mark = if changed { " (edited after you read it)" } else { "" };
                whole.push(format!("- {name} lines {}{mark}", short_list(&stands)));
            }
            if !left.is_empty() {
                gone.push(format!("- {name} lines {}", short_list(&left)));
            }
        }
        if gone.is_empty() && other_cuts == 0 && self.shortened_thoughts == 0 {
            return None;
        }
        let mut end = String::new();
        if other_cuts > 0 {
            end.push_str(&format!("\n{other_cuts} other old outputs are cut."));
        }
        if self.shortened_thoughts > 0 {
            end.push_str("\nYour older long thoughts were shortened to their last lines.");
        }
        let mut text =
            "Older results above were shortened to free context. Nothing was summarized.".to_string();
        // The first list may take most of the room, the second what is left.
        for (heading, entries, share) in [
            ("Still whole above, no need to read again:", whole, 65),
            ("Now a card, or cut; for more, read only the lines you need:", gone, 100),
        ] {
            if entries.is_empty() {
                continue;
            }
            text.push_str(&format!("\n\n{heading}"));
            let count = entries.len();
            let limit = (PRUNE_MESSAGE_MAX_CHARS - end.len() - crate::notebook::NOTEBOOK_HEAD.len() - 40)
                * share
                / 100;
            for (at, entry) in entries.iter().enumerate() {
                if text.chars().count() + entry.chars().count() + 1 > limit {
                    text.push_str(&format!("\n({} more files)", count - at));
                    break;
                }
                text.push('\n');
                text.push_str(entry);
            }
        }
        if !end.is_empty() {
            text.push('\n');
            text.push_str(&end);
        }
        Some(text)
    }
}

/// The modes of a `compaction/prune` that carries its new content.
pub const CARD_MODE: &str = "card";
pub const THINKING_MODE: &str = "thinking";
/// The mode of an engine message a newer one replaces (the 2026-12-25
/// audit).
pub const NOTES_MODE: &str = "notes";
/// The mode of the fold of applied edits (2026-12-26): a whole range of old
/// edit and write calls — their assistant messages and tool results — replaced
/// by one short user note.
pub const APPLIED_MODE: &str = "applied";
/// The one short line an engine message a newer one replaces becomes.
pub const HARNESS_NOTE_LINE: &str = "[older notes from the harness, replaced by newer ones]";
/// The start of the note a fold leaves (2026-12-26): compaction's `fold_note`
/// writes it, and the edit and write tools refuse it back as file content.
/// The newline is real on purpose: Rust source that spells the note with
/// `\n` inside a string must still be editable.
pub const FOLD_NOTE_START: &str =
    "<system-reminder>\nAlready applied, removed to save context:";
/// The `source.kind` of the task-list reminder, as the loop logs it.
const REMINDER_KIND: &str = "todo-reminder";

struct UnitWork {
    lines: Lines,
    name: Option<String>,
    /// Offsets of the signature's lines in the read.
    signature: Option<(usize, usize)>,
    /// Bytes in the request when whole, and as its signature.
    whole: usize,
    shown: usize,
    kept: bool,
}

struct Work<'a> {
    index: usize,
    content: String,
    now: usize,
    order: u64,
    read: Option<&'a Read>,
    /// Empty for a result that is no card: it is cut like today.
    units: Vec<UnitWork>,
    is_cut: bool,
    /// The offsets of the used lines the card shows (2026-12-27): picked once
    /// the choice is made, before the cards are written.
    used: Vec<usize>,
}

impl Work<'_> {
    /// Cuts the result and returns the bytes it frees.
    fn cut(&mut self) -> f64 {
        if self.is_cut {
            return 0.0;
        }
        self.is_cut = true;
        self.now as f64 - json_string(&cut_text(&self.content)).len() as f64
    }

    /// The bytes the card frees as the units stand now. The choice prices the
    /// card as it is made today, whatever the kind (2026-12-27): the room
    /// [`Ledger::choose`] adds to `need` covers what the kind adds on top.
    fn freed(&self) -> f64 {
        if self.units.iter().all(|unit| unit.kept) {
            return 0.0;
        }
        let read = self.read.expect("only a read has units");
        let kept: Vec<Lines> = self.kept();
        let body: usize =
            self.units.iter().map(|unit| if unit.kept { unit.whole } else { unit.shown }).sum();
        let size = json_string(&card_head(read, &kept, CardKind::Signatures)).len() + body;
        (self.now as f64 - size as f64).max(0.0)
    }

    /// The characters the read lets go: the whole size of the units that do
    /// not stand (2026-12-27) — the room the used lines of the card may take.
    fn lets_go(&self) -> usize {
        self.units.iter().filter(|unit| !unit.kept).map(|unit| unit.whole).sum()
    }

    fn kept(&self) -> Vec<Lines> {
        let mut kept = Vec::new();
        for unit in self.units.iter().filter(|unit| unit.kept) {
            add_range(&mut kept, unit.lines.0, unit.lines.1);
        }
        kept
    }

    fn card(&self, kind: CardKind) -> (String, Vec<Lines>) {
        let read = self.read.expect("only a read has units");
        let lines: Vec<&str> = read.text.split('\n').collect();
        let kept = self.kept();
        let mut content = card_head(read, &kept, kind);
        for unit in &self.units {
            let offset = |line: usize| line - read.range.0;
            if unit.kept {
                for line in &lines[offset(unit.lines.0)..=offset(unit.lines.1)] {
                    content.push('\n');
                    content.push_str(line);
                }
            } else {
                // The signature and the used lines, in file order
                // (2026-12-27), each through [`short_line`].
                let mut shown: Vec<usize> = Vec::new();
                if let Some((first, last)) = unit.signature {
                    shown.extend(first..=last);
                }
                let span = (unit.lines.0 - read.range.0)..=(unit.lines.1 - read.range.0);
                shown.extend(self.used.iter().copied().filter(|offset| span.contains(offset)));
                shown.sort_unstable();
                shown.dedup();
                for at in shown {
                    content.push('\n');
                    content.push_str(&short_line(lines[at]));
                }
            }
        }
        (content, kept)
    }
}

fn finish(works: Vec<Work>, mut choice: Choice, kind: CardKind) -> Choice {
    for work in &works {
        if work.is_cut {
            choice.rewrites.push((work.index, Rewrite::Cut));
        } else if work.freed() > 0.0 {
            let (content, kept) = work.card(kind);
            // Never larger than what it replaces.
            if json_string(&content).len() < work.now {
                choice.rewrites.push((work.index, Rewrite::Card { content, kept }));
            }
        }
    }
    choice
}

/// The first line of a card: what it is, and what it takes to have the text.
fn card_head(read: &Read, kept: &[Lines], kind: CardKind) -> String {
    let rest = match kind {
        CardKind::Signatures => "signatures only",
        CardKind::UsedLines => "signatures and the lines you used",
    };
    let whole = match kept {
        [] => match kind {
            CardKind::Signatures => "Signatures only".to_string(),
            CardKind::UsedLines => "Signatures and the lines you used".to_string(),
        },
        kept => format!("Whole: lines {}. The rest: {rest}", list(kept)),
    };
    format!(
        "[card of an earlier read: {} lines {}-{}. {whole}. For more, read only the lines you need]",
        read.path.display(),
        read.range.0,
        read.range.1
    )
}

/// A result cut the way it always was: trimmed when large, masked otherwise.
pub fn cut_text(content: &str) -> String {
    if content.chars().count() > PRUNE_THRESHOLD_CHARS {
        prune_text(content, PRUNE_HEAD_CHARS, PRUNE_TAIL_CHARS)
    } else {
        mask_text(content, MASK_HEAD_CHARS)
    }
}

/// The `file_path` argument of a tool call's JSON arguments, when there is
/// one (the fold of applied edits, 2026-12-26).
fn file_argument(arguments: &str) -> Option<String> {
    serde_json::from_str::<Value>(arguments)
        .ok()?
        .get("file_path")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn short_line(line: &str) -> String {
    match line.char_indices().nth(SIGNATURE_LINE_CHARS) {
        Some((end, _)) => format!("{} [...]", &line[..end]),
        None => line.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------

fn touch(a: Lines, b: Lines) -> bool {
    a.0 <= b.1 && b.0 <= a.1
}

fn add_all(ranges: &mut Vec<Lines>, more: &[Lines]) {
    for (first, last) in more {
        add_range(ranges, *first, *last);
    }
}

fn intersect(ranges: &[Lines], with: Lines) -> Vec<Lines> {
    let cut = |range: &Lines| (range.0.max(with.0), range.1.min(with.1));
    ranges.iter().filter(|range| touch(**range, with)).map(cut).collect()
}

/// The lines of `ranges` that are in none of `without`.
fn subtract(ranges: &[Lines], without: &[Lines]) -> Vec<Lines> {
    let mut out = ranges.to_vec();
    for hole in without {
        let mut next = Vec::with_capacity(out.len() + 1);
        for range in out {
            if !touch(range, *hole) {
                next.push(range);
                continue;
            }
            if range.0 < hole.0 {
                next.push((range.0, hole.0 - 1));
            }
            if range.1 > hole.1 {
                next.push((hole.1 + 1, range.1));
            }
        }
        out = next;
    }
    out
}

/// The lines of a file that stand whole somewhere in the conversation.
fn standing(slots: &[Option<Note>], path: &Path) -> Vec<Lines> {
    let mut out = Vec::new();
    for note in slots.iter().flatten() {
        if note.read.as_ref().is_some_and(|read| read.path == path) {
            add_all(&mut out, &note.standing());
        }
    }
    out
}

fn list(ranges: &[Lines]) -> String {
    let parts: Vec<String> = ranges.iter().map(|(first, last)| format!("{first}-{last}")).collect();
    parts.join(", ")
}

/// At most ten ranges, for a message with little room.
fn short_list(ranges: &[Lines]) -> String {
    match ranges.len().checked_sub(10) {
        Some(more) if more > 0 => format!("{} (+{more} more)", list(&ranges[..10])),
        _ => list(ranges),
    }
}

fn lines_of(value: Option<&Value>) -> Vec<Lines> {
    let ranges = value.and_then(Value::as_array).into_iter().flatten();
    ranges
        .filter_map(|range| {
            let bound = |at: usize| range.get(at).and_then(Value::as_u64).map(|line| line as usize);
            Some((bound(0)?, bound(1)?))
        })
        .collect()
}

/// The text of a line without the number the tool put before it.
fn bare(line: &str) -> &str {
    line.split_once(": ").map_or("", |(_, text)| text)
}

/// Where the text of an edit was in the read, when it was there.
fn find_lines(read: &Read, old: &str) -> Option<Lines> {
    let old = old.replace("\r\n", "\n");
    if read.text.is_empty() || old.trim().is_empty() {
        return None;
    }
    let text: String = read.text.split('\n').flat_map(|line| [bare(line), "\n"]).collect();
    let start = text.find(&old)?;
    let first = read.range.0 + text[..start].matches('\n').count();
    Some((first, first + old.trim_end_matches('\n').matches('\n').count()))
}

/// The identifiers of a text that are long enough to count as names.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| word.len() >= NAME_CHARS && !word.starts_with(|c: char| c.is_ascii_digit()))
}

/// The names that can serve a used line (2026-12-27): words of [`words`] with
/// [`USED_NAME_CHARS`] characters or more that are none of [`NO_NAMES`].
fn names(text: &str) -> impl Iterator<Item = &str> {
    words(text)
        .filter(|word| word.chars().count() >= USED_NAME_CHARS && !NO_NAMES.contains(word))
}

// ---------------------------------------------------------------------------
// Functions
// ---------------------------------------------------------------------------

/// A run of lines of one read, by offset: a definition, or what lies between
/// two (no signature then).
#[derive(Debug, PartialEq, Eq)]
struct Unit {
    first: usize,
    last: usize,
    name: Option<String>,
    signature: Option<(usize, usize)>,
}

type Splitter = fn(&[&str]) -> Vec<Unit>;

fn language(path: &Path) -> Option<Splitter> {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("rs") => Some(rust_units),
        Some("py") => Some(python_units),
        Some("md") => Some(markdown_units),
        _ => None,
    }
}

/// Splits the numbered lines of a read. The units cover every line once.
fn split(path: &Path, numbered: &str) -> Vec<Unit> {
    let lines: Vec<&str> = numbered.split('\n').map(bare).collect();
    let mut out = Vec::new();
    let mut next = 0;
    let between = |first: usize, last: usize| Unit { first, last, name: None, signature: None };
    for unit in language(path).map(|units| units(&lines)).unwrap_or_default() {
        if unit.first > next {
            out.push(between(next, unit.first - 1));
        }
        next = unit.last + 1;
        out.push(unit);
    }
    if next < lines.len() {
        out.push(between(next, lines.len() - 1));
    }
    out
}

fn rust_units(lines: &[&str]) -> Vec<Unit> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let first = at;
        at += 1;
        let text = lines[first].trim_start();
        let visible = text.strip_prefix("pub ").unwrap_or(text);
        let constant = ["static ", "type "].iter().find_map(|word| visible.strip_prefix(word));
        let label = match constant {
            Some(rest) => {
                let rest = rest.strip_prefix("mut ").unwrap_or(rest);
                format!("const {}", identifier(rest))
            }
            None => match rust_label(text) {
                Some(label) => label,
                None => continue,
            },
        };
        let (word, name) = label.split_once(' ').unwrap_or((label.as_str(), ""));
        let name = Some(identifier(name).to_string()).filter(|name| !name.is_empty());
        let (last, signature) = match word {
            "fn" => {
                let (head, last) = function_lines(lines, first);
                (last, (first, head))
            }
            "struct" | "enum" => {
                let (_, last) = function_lines(lines, first);
                (last, (first, last))
            }
            "const" => {
                let end = lines[first..].iter().position(|line| line.trim_end().ends_with(';'));
                let last = first + end.unwrap_or(0);
                let size: usize = lines[first..=last].iter().map(|line| line.chars().count()).sum();
                (last, (first, if size <= CONSTANT_CHARS { last } else { first }))
            }
            // `impl`, `trait` and `mod` only open: what they hold has its own.
            _ => {
                out.push(Unit { first, last: first, name: None, signature: Some((first, first)) });
                continue;
            }
        };
        out.push(Unit { first, last, name, signature: Some(signature) });
        at = last + 1;
    }
    out
}

fn python_units(lines: &[&str]) -> Vec<Unit> {
    let mut out: Vec<Unit> = Vec::new();
    for (first, line) in lines.iter().enumerate() {
        let text = line.trim_start();
        let text = text.strip_prefix("async ").unwrap_or(text);
        let opens = ["def ", "class "].iter().find_map(|word| text.strip_prefix(word));
        let name = identifier(opens.unwrap_or(line));
        let is_constant = || {
            let after = line[name.len()..].trim_start();
            !name.is_empty()
                && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                && (after.starts_with('=') || after.starts_with(':'))
        };
        if opens.is_none() && !is_constant() {
            continue;
        }
        if let Some(open) = out.last_mut()
            && open.last >= first
        {
            // A class gives way to its methods; a function keeps the ones
            // inside it.
            let is_class = lines[open.first].trim_start().starts_with("class ");
            if !is_class || open.signature.is_some_and(|(_, last)| last >= first) {
                continue;
            }
            open.last = first - 1;
        }
        let (mut last, mut head) = (first, first);
        if opens.is_some() {
            while head + 1 < lines.len() && !lines[head].trim_end().ends_with(':') {
                head += 1;
            }
            let indent = indent_of(line);
            last = head;
            for (at, line) in lines.iter().enumerate().skip(head + 1) {
                if line.trim().is_empty() {
                    continue;
                }
                if indent_of(line) <= indent {
                    break;
                }
                last = at;
            }
        }
        out.push(Unit {
            first,
            last,
            name: Some(name.to_string()),
            signature: Some((first, head)),
        });
    }
    out
}

fn markdown_units(lines: &[&str]) -> Vec<Unit> {
    let heads = crate::notebook::symbols(Path::new("x.md"), &lines.join("\n"));
    let starts: Vec<usize> = heads.iter().map(|symbol| symbol.line - 1).collect();
    let ends = starts.iter().skip(1).copied().chain([lines.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(first, end)| Unit {
            first: *first,
            last: end - 1,
            name: None,
            signature: Some((*first, *first)),
        })
        .collect()
}
