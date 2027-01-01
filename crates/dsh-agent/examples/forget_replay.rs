//! Runs the real compactor over real session logs, without a model: what
//! forget by use would have cut, how often, and that a resume from the events
//! it logs rebuilds the same bytes. The logs are only read.
//!
//! Usage: cargo run --release -p dsh-agent --example forget_replay -- \
//!     [--root DIR] [-n 150] [--keep-thinking] [--no-notebook] [--fold-edits]
//!
//! The logged messages are appended in order. A request is priced at the
//! tokens per byte the session's own last usage gives, and a summary is a text
//! of the median size. `tools/forget.py` compares the policies; this one shows
//! that the engine does what the chosen one promised.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use dsh_agent::agent_loop::{ApprovalAskInfo, ApprovalRecord, RetryRecord, SessionLog, TurnEnd};
use dsh_agent::compaction::{Batch, Compactor, DEFAULT_COMPACT_AT, Summarizer};
use dsh_agent::conversation::Conversation;
use dsh_agent::forget::NOTES_MODE;
use dsh_agent::notebook::{NOTEBOOK_KIND, Notebook};
use dsh_agent::session_log::{FILE_NAME, resolve_root};
use dsh_agent::{Message, RequestHead, ToolCall};
use dsh_llm::{Block, Turn};
use dsh_protocol::{CompactionPruneData, CompactionSummaryData, EventData, Record, parse_line};
use serde_json::{Value, json};

const THREADS: usize = 4;
const SUMMARY_CHARS: usize = 11_000;

#[derive(Default)]
struct Totals {
    sessions: usize,
    batches: usize,
    close: usize,
    deep: usize,
    used_let_go: usize,
    pinned_let_go: usize,
    /// Batches that had to let something in use, or pinned, go.
    used_batches: usize,
    pinned_batches: usize,
    summaries: usize,
    cards: usize,
    cuts: usize,
    thoughts: usize,
    /// Engine notes a newer one replaced.
    notes: usize,
    /// Edit and write calls the fold of applied edits took away.
    folded: usize,
    /// Largest prune message, in characters.
    message: usize,
    freed: Vec<f64>,
    /// The microseconds of every step with a prune.
    slowest: u128,
}

/// The log of the replay: it folds the engine's own events into the notebook,
/// as the session writer does, and applies them to a second conversation, as a
/// resume does.
struct Fold {
    notebook: Rc<RefCell<Notebook>>,
    mirror: Vec<Message>,
    totals: Totals,
    batches: usize,
}

impl Fold {
    fn prune(&mut self, index: u64, extra: Value) {
        let data: CompactionPruneData = serde_json::from_value(json!({
            "shadowedRange": {"start": index, "end": index}, "shadowedSeqs": [index],
            "shadowedTokenCount": 0, "mode": extra["mode"], "kept": extra["kept"],
        }))
        .expect("a prune event");
        self.notebook.borrow_mut().fold("compaction/prune", &EventData::CompactionPrune(data));
    }
}

impl SessionLog for Fold {
    fn turn_start(&mut self, _: u64) {}
    fn user_message(&mut self, _: u64, _: &str, _: &str) {}
    fn request_header(&mut self) {}
    fn step_start(&mut self, _: u64, _: u64) {}
    fn assistant_message(&mut self, _: u64, _: u64, _: &Turn) {}
    fn tool_call(&mut self, _: u64, _: u64, _: &ToolCall) {}
    fn tool_result(&mut self, _: u64, _: u64, _: &str, _: &str, _: bool) {}
    fn approval_asked(&mut self, _: &ApprovalAskInfo) {}
    fn approval_decided(&mut self, _: &ApprovalRecord) {}
    fn compaction_start(&mut self, _: u64, _: &str) {}
    fn compaction_summary(
        &mut self,
        _: &str,
        summary: &str,
        first: u64,
        last: u64,
        _: u64,
        _: u64,
        _: &Value,
        _: &str,
    ) {
        self.totals.summaries += 1;
        let data: CompactionSummaryData = serde_json::from_value(json!({
            "compactionId": "x", "shadowedRange": {"start": first, "end": last},
            "shadowedSeqs": [], "shadowedTokenCount": 0, "maxTokens": 0,
        }))
        .expect("a summary event");
        self.notebook.borrow_mut().fold("compaction/summary", &EventData::CompactionSummary(data));
        let text = format!(
            "{}\n\n{}{summary}{}",
            dsh_agent::compaction::CHECKPOINT_PREAMBLE,
            dsh_agent::compaction::SUMMARY_OPEN_TAG,
            dsh_agent::compaction::SUMMARY_CLOSE_TAG
        );
        self.mirror.splice(first as usize..=last as usize, [Message::User(text)]);
    }
    fn compaction_end(&mut self, _: u64, _: &str) {}
    fn compaction_end_error(&mut self, _: u64, _: &str, error: &str) {
        eprintln!("a summary failed: {error}");
    }
    fn compaction_prune(&mut self, index: u64, _: u64, head: u64, tail: u64, mode: &str) {
        self.totals.cuts += 1;
        self.prune(index, json!({"mode": mode}));
        let Message::ToolResult { content, .. } = &mut self.mirror[index as usize] else {
            panic!("a cut rewrites a tool result");
        };
        *content = match mode {
            "trim" => dsh_agent::compaction::prune_text(content, head as usize, tail as usize),
            _ => dsh_agent::compaction::mask_text(content, head as usize),
        };
    }
    fn compaction_rewrite(&mut self, index: u64, _: u64, mode: &str, text: &str, kept: &[(usize, usize)]) {
        self.prune(index, json!({"mode": mode, "kept": kept}));
        match &mut self.mirror[index as usize] {
            Message::ToolResult { content, .. } => {
                // The card decision weighs the request, and the request JSON-
                // encodes each content, so the replay compares the encoded
                // sizes the decision itself used.
                assert!(
                    serde_json::to_string(text).unwrap().len()
                        < serde_json::to_string(&*content).unwrap().len(),
                    "a card is never larger"
                );
                self.totals.cards += 1;
                *content = text.to_string();
            }
            Message::Assistant { reasoning_content, .. } => {
                assert!(text.len() < reasoning_content.len());
                self.totals.thoughts += 1;
                *reasoning_content = text.to_string();
            }
            Message::User(content) if mode == NOTES_MODE => {
                assert!(text.len() < content.len(), "a replaced note is never larger");
                self.totals.notes += 1;
                *content = text.to_string();
            }
            Message::User(_) => panic!("a user message is never rewritten"),
        }
    }
    fn compaction_fold(&mut self, first: u64, last: u64, shadowed_token_count: u64, note: &str) {
        // The fold of applied edits: one user note replaces the whole range, so
        // the mirror splices the range and the notebook folds the event, as a
        // resume does. The note is not a message the user typed.
        let data: CompactionPruneData = serde_json::from_value(json!({
            "shadowedRange": {"start": first, "end": last}, "shadowedSeqs": [],
            "shadowedTokenCount": shadowed_token_count, "mode": "applied", "note": note,
        }))
        .expect("a fold event");
        self.notebook.borrow_mut().fold("compaction/prune", &EventData::CompactionPrune(data));
        self.mirror.splice(first as usize..=last as usize, [Message::User(note.to_string())]);
    }
    fn compaction_batch(&mut self, batch: &Batch) {
        self.batches += 1;
        let totals = &mut self.totals;
        totals.batches += 1;
        totals.folded += batch.folded;
        totals.close += usize::from(batch.steps_since_last.is_some_and(|steps| steps <= 10));
        totals.deep += usize::from(batch.target_share < 0.7);
        totals.used_let_go += batch.used_let_go;
        totals.pinned_let_go += batch.pinned_let_go;
        totals.used_batches += usize::from(batch.used_let_go > 0);
        totals.pinned_batches += usize::from(batch.pinned_let_go > 0);
        totals.freed.push(batch.tokens_before as f64 - batch.tokens_after as f64);
    }
    fn llm_retry(&mut self, _: u64, _: u64, _: &RetryRecord) {}
    fn step_end(&mut self, _: u64, _: u64) {}
    fn turn_end(&mut self, _: u64, _: TurnEnd) {}
}

struct FixedSummary;

impl Summarizer for FixedSummary {
    fn summarize(&mut self, _: &str) -> Result<Turn, String> {
        let content = vec![Block::Text("s".repeat(SUMMARY_CHARS))];
        Ok(Turn { content, stop_reason: "stop".to_string(), usage: Value::Null })
    }
}

fn main() {
    let (mut root, mut count, mut keep_thinking, mut notebook, mut fold_edits) =
        (None, 150, false, true, false);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = args.next().map(PathBuf::from),
            "-n" => count = args.next().and_then(|n| n.parse().ok()).expect("-n takes a number"),
            "--keep-thinking" => keep_thinking = true,
            "--no-notebook" => notebook = false,
            "--fold-edits" => fold_edits = true,
            other => panic!("unknown argument: {other}"),
        }
    }
    let root = resolve_root(root.as_deref()).expect("the session root resolves");
    let list = |dir: &Path| {
        let read = std::fs::read_dir(dir).into_iter().flatten().flatten();
        read.map(|entry| entry.path()).collect::<Vec<PathBuf>>()
    };
    let mut logs: Vec<(SystemTime, PathBuf)> = Vec::new();
    for session in list(&root).iter().flat_map(|project| list(project)) {
        let log = session.join(FILE_NAME);
        if let Ok(modified) = std::fs::metadata(&log).and_then(|meta| meta.modified()) {
            logs.push((modified, log));
        }
    }
    logs.sort();
    logs.reverse();
    logs.truncate(count);
    let parts: Vec<Totals> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..THREADS)
            .map(|index| {
                let logs = &logs;
                scope.spawn(move || {
                    let part = logs.iter().skip(index).step_by(THREADS);
                    part.filter_map(|(_, log)| replay(log, keep_thinking, notebook, fold_edits))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers.into_iter().flat_map(|worker| worker.join().expect("a replay ends")).collect()
    });
    let sum = |field: fn(&Totals) -> usize| parts.iter().map(field).sum::<usize>();
    let mut freed: Vec<f64> = parts.iter().flat_map(|part| part.freed.clone()).collect();
    freed.sort_by(f64::total_cmp);
    let sessions = sum(|part| part.sessions).max(1);
    println!("{sessions} sessions that pass the trigger; every resume rebuilt the same bytes");
    println!(
        "batches {} ({:.1} per session), within 10 steps of the last {}, to 65% {}, median freed {:.0} tokens",
        sum(|part| part.batches),
        sum(|part| part.batches) as f64 / sessions as f64,
        sum(|part| part.close),
        sum(|part| part.deep),
        freed.get(freed.len() / 2).copied().unwrap_or(0.0)
    );
    println!(
        "summaries {}, cards {}, cut results {}, shortened thoughts {}, replaced notes {}, folded edit steps {}",
        sum(|part| part.summaries),
        sum(|part| part.cards),
        sum(|part| part.cuts),
        sum(|part| part.thoughts),
        sum(|part| part.notes),
        sum(|part| part.folded)
    );
    println!(
        "functions in use let go {} (in {} batches), pinned ones {} (in {}); largest message after a prune {} characters; slowest prune {} ms",
        sum(|part| part.used_let_go),
        sum(|part| part.used_batches),
        sum(|part| part.pinned_let_go),
        sum(|part| part.pinned_batches),
        parts.iter().map(|part| part.message).max().unwrap_or(0),
        parts.iter().map(|part| part.slowest).max().unwrap_or(0) / 1_000
    );
}

fn replay(log: &Path, keep_thinking: bool, with_notebook: bool, fold_edits: bool) -> Option<Totals> {
    let content = std::fs::read_to_string(log).ok()?;
    if !content.contains("\"type\":\"compaction/") {
        return None;
    }
    let head = RequestHead {
        model: "replay".to_string(),
        max_completion_tokens: 32_768,
        reasoning_effort: "low".to_string(),
    };
    let mut live = Conversation::new(&head);
    // The conversation the session really had, for the price of a byte.
    let mut real: Vec<usize> = Vec::new();
    let mut fold = Fold {
        notebook: Rc::new(RefCell::new(Notebook::new(Path::new("/")))),
        mirror: Vec::new(),
        totals: Totals { sessions: 1, ..Totals::default() },
        batches: 0,
    };
    let (mut opening, mut opened) = (0, false);
    let mut compactor: Option<Compactor> = None;
    let bytes_of = |message: &Message| {
        let mut one = Conversation::new(&head);
        let before = one.messages_end();
        one.push(message);
        one.messages_end() - before
    };
    let fixed = Conversation::new(&head).request().len();
    for line in content.lines() {
        let event = match parse_line(line) {
            Ok(Record::Header(header)) => {
                let cwd = header.cwd.unwrap_or("/".to_string());
                fold.notebook = Rc::new(RefCell::new(Notebook::new(Path::new(&cwd))));
                continue;
            }
            Ok(Record::Event(event)) => event,
            _ => continue,
        };
        let message = match &event.data {
            EventData::CompactionPrune(data) => {
                // What the real session paid for: only its size matters here.
                let index = data.shadowed_range["start"].as_u64()? as usize;
                let kept = data.extra.get("headChars").and_then(Value::as_u64).unwrap_or(0)
                    + data.extra.get("tailChars").and_then(Value::as_u64).unwrap_or(0);
                if let Some(size) = real.get_mut(index) {
                    *size = (*size).min(kept as usize + 200);
                }
                continue;
            }
            EventData::CompactionSummary(data) => {
                let (start, end) =
                    (data.shadowed_range["start"].as_u64()?, data.shadowed_range["end"].as_u64()?);
                if (end as usize) < real.len() {
                    let size = data.extra.get("summary").map_or(0, |text| text.to_string().len()) + 600;
                    real.splice(start as usize..=end as usize, [size]);
                }
                continue;
            }
            EventData::UserMessage(data) => {
                let text = data.content[0]["text"].as_str().unwrap_or_default().to_string();
                let kind = data.source.get("kind").and_then(Value::as_str).unwrap_or("user");
                let message = Message::User(text);
                if kind == NOTEBOOK_KIND {
                    real.push(bytes_of(&message));
                    continue;
                }
                opening += usize::from(!opened);
                Some(message)
            }
            EventData::AssistantMessage(data) => {
                opened = true;
                let compactor = compactor.get_or_insert_with(|| {
                    Compactor::new(opening, DEFAULT_COMPACT_AT)
                        .with_notebook(with_notebook.then(|| Rc::clone(&fold.notebook)))
                        .with_keep_thinking(keep_thinking)
                        .with_fold_edits(fold_edits)
                });
                // The request goes out now: first the check the loop makes.
                let batches = fold.batches;
                let started = std::time::Instant::now();
                compactor
                    .before_call(&mut live, &mut FixedSummary, &mut fold, 1, None)
                    .expect("the request fits");
                if fold.batches > batches || compactor.conversation_changed() {
                    let totals = &mut fold.totals;
                    totals.slowest = totals.slowest.max(started.elapsed().as_micros());
                    let mut resumed = Conversation::new(&head);
                    for message in &fold.mirror {
                        resumed.push(message);
                    }
                    assert_eq!(resumed.request(), live.request(), "{}", log.display());
                    if !fold.notebook.borrow().summary_due()
                        && let Some(text) = compactor.notebook_delivery()
                    {
                        totals.message = totals.message.max(text.chars().count());
                    }
                }
                let usage = data.usage.as_ref();
                let prompt = usage
                    .map_or(0, |usage| usage.input_tokens + usage.cache_read_tokens.unwrap_or(0));
                if prompt > 0 {
                    let ratio = prompt as f64 / (fixed + real.iter().sum::<usize>()) as f64;
                    let bytes = live.request().len();
                    let output = usage.map_or(0, |usage| usage.output_tokens);
                    let usage = json!({
                        "inputTokens": (bytes as f64 * ratio) as u64,
                        "cacheReadTokens": 0,
                        "outputTokens": output,
                    });
                    compactor.on_response(bytes, live.messages_end(), &usage);
                }
                assistant(&data.message, data.interrupted == Some(true))
            }
            EventData::ToolResult(data) => Some(Message::ToolResult {
                content: data.message["content"][0]["text"].as_str().unwrap_or_default().to_string(),
                tool_call_id: data.message["source"]["callId"].as_str().unwrap_or_default().to_string(),
            }),
            _ => None,
        };
        fold.notebook.borrow_mut().fold(&event.ty, &event.data);
        if let Some(message) = message {
            real.push(bytes_of(&message));
            live.push(&message);
            fold.mirror.push(message);
        }
    }
    (fold.totals.batches + fold.totals.summaries > 0).then_some(fold.totals)
}

/// One logged reply as the conversation carries it.
fn assistant(message: &Value, interrupted: bool) -> Option<Message> {
    let (mut content, mut reasoning_content, mut tool_calls) = (None, String::new(), Vec::new());
    for block in message["content"].as_array()? {
        let text = |key: &str| block[key].as_str().unwrap_or_default().to_string();
        match block["type"].as_str()? {
            "reasoning" => reasoning_content = text("text"),
            "text" => content = Some(text("text")).filter(|text| !text.is_empty()),
            "tool-call" => {
                tool_calls.push(ToolCall { id: text("id"), name: text("name"), arguments: text("arguments") });
            }
            _ => {}
        }
    }
    (interrupted || content.is_some() || !tool_calls.is_empty())
        .then_some(Message::Assistant { content, reasoning_content, tool_calls })
}
