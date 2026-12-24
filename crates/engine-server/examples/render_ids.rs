//! Renders the session bodies of scratch/drafter/data/bodies.jsonl to token
//! ids: scratch/drafter/data/seqs.jsonl.
//!
//! Each body is rendered with [`engine_prompt::render`] and the segments
//! encoded with the engine tokenizer (scratch/e2/tok) the way the engine
//! does: every segment encoded on its own, special segments letting the
//! protocol literals through, data segments never. `render` always ends with
//! the opening "<|im_start|>assistant\n<think>" for the next reply; those
//! last tokens are cut.
//!
//! Spans: for every assistant message, [start, end) where start is the first
//! token after its "<think>" and end is just past its "<|im_end|>". The
//! tokens are found by their ids in the token stream, never by searching
//! text: a session may carry "<think>" or "<|im_end|>" as plain data, and a
//! data segment never emits the literal's id, so the id scan sees only the
//! protocol tokens.
//!
//! Output line: {"session", "mtime", "kind": "agent", "ids", "spans",
//! "last_prompt"}.
//!
//! Usage: `cargo run --release -p engine-server --example render_ids
//! [bodies.jsonl [seqs.jsonl [tok-dir]]]` — defaults from the workspace root.

use engine_tokenizer::Tokenizer;
use std::io::{BufRead, BufReader, Write};

/// One rendered sequence: its token ids and the written spans.
type Rendered = (Vec<u32>, Vec<(usize, usize)>);

/// One input line of bodies.jsonl.
struct Row {
    session: String,
    mtime: i64,
    last_prompt: Option<i64>,
    body: serde_json::Value,
}

/// The id of `text` encoded as one segment, which must come out as exactly
/// one token (StopIds::lookup in engine-core does the same).
fn one_token(tok: &mut Tokenizer, text: &str) -> Result<u32, String> {
    let made = tok.encode([(text, true)].into_iter());
    if made.len() != 1 {
        return Err(format!("{text:?} is {} tokens, not one", made.len()));
    }
    Ok(made[0])
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let pick = |i: usize, rel: &str| -> std::path::PathBuf {
        match args.get(i) {
            Some(p) => std::path::PathBuf::from(p),
            None => root.join(rel),
        }
    };
    let in_path = pick(0, "scratch/drafter/data/bodies.jsonl");
    let out_path = pick(1, "scratch/drafter/data/seqs.jsonl");
    let tok_dir = pick(2, "scratch/e2/tok");

    let mut tok = match Tokenizer::load(&tok_dir) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("tokenizer: {e}");
            std::process::exit(1);
        }
    };
    // The protocol token ids the spans are found by.
    let id_think = match one_token(&mut tok, "<think>") {
        Ok(id) => id,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let id_im_end = match one_token(&mut tok, "<|im_end|>") {
        Ok(id) => id,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let file = match std::fs::File::open(&in_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{}: {e}", in_path.display());
            std::process::exit(1);
        }
    };
    let out = match std::fs::File::create(&out_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{}: {e}", out_path.display());
            std::process::exit(1);
        }
    };
    let mut out = std::io::BufWriter::new(out);

    let mut n_ok = 0usize;
    let mut n_err = 0usize;
    for (i, line) in BufReader::new(file).lines().enumerate() {
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                eprintln!("line {}: read: {e}", i + 1);
                n_err += 1;
                continue;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let mut v: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("line {}: json: {e}", i + 1);
                n_err += 1;
                continue;
            }
        };
        let row = Row {
            session: v["session"].as_str().unwrap_or_default().to_string(),
            mtime: v["mtime"].as_i64().unwrap_or_default(),
            last_prompt: v["last_prompt"].as_i64(),
            body: v["body"].take(),
        };
        match render_seq(&mut tok, id_think, id_im_end, &row.body) {
            Ok((ids, spans)) => {
                let rec = serde_json::json!({
                    "session": row.session,
                    "mtime": row.mtime,
                    "kind": "agent",
                    "ids": ids,
                    "spans": spans.iter().map(|&(s, e)| serde_json::json!([s, e]))
                        .collect::<Vec<_>>(),
                    "last_prompt": row.last_prompt,
                });
                if let Err(e) = writeln!(out, "{rec}") {
                    eprintln!("write: {e}");
                    std::process::exit(1);
                }
                n_ok += 1;
            }
            Err(e) => {
                eprintln!("line {} ({}): {e}", i + 1, row.session);
                n_err += 1;
            }
        }
    }
    if let Err(e) = out.flush() {
        eprintln!("flush: {e}");
        std::process::exit(1);
    }
    println!("rendered {n_ok} bodies, {n_err} errors -> {}", out_path.display());
    if n_err > 0 {
        std::process::exit(2);
    }
}

/// One body to its ids and spans: render, encode every segment on its own,
/// cut the trailing opening, then find the spans by token id.
fn render_seq(
    tok: &mut Tokenizer,
    id_think: u32,
    id_im_end: u32,
    body: &serde_json::Value,
) -> Result<Rendered, String> {
    let segs = engine_prompt::render(body)?;
    // Every segment encoded on its own, as the engine's encode_prompt does.
    let mut ids: Vec<u32> = Vec::new();
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(segs.len());
    for s in &segs {
        let made = tok.encode(std::iter::once((s.text.as_ref(), s.special)));
        ranges.push((ids.len(), ids.len() + made.len()));
        ids.extend_from_slice(&made);
    }

    // The trailing opening: "<|im_start|>assistant\n" then "<think>", both
    // special. Cut their tokens; anything after a "<think>" (an effort-off
    // "</think>") is kept.
    let mut k = segs.len();
    while k > 0 && segs[k - 1].special && segs[k - 1].text == "</think>" {
        k -= 1;
    }
    if k < 2 || !segs[k - 1].special || segs[k - 1].text != "<think>"
        || !segs[k - 2].special || segs[k - 2].text != "<|im_start|>assistant\n"
    {
        return Err("the render does not end with the assistant opening".into());
    }
    let a = ranges[k - 2].0;
    let b = ranges[k - 1].1;
    let tail: Vec<u32> = ids.split_off(a);
    let tail: Vec<u32> = tail[b - a..].to_vec();
    ids.extend_from_slice(&tail);

    // Spans by token id: every "<think>" starts a written block, its
    // "<|im_end|>" closes it; start is the first token after the "<think>",
    // end just past the "<|im_end|>".
    let ends: Vec<usize> = ids
        .iter()
        .enumerate()
        .filter(|&(_, &id)| id == id_im_end)
        .map(|(i, _)| i)
        .collect();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut j = 0usize;
    for (t, &id) in ids.iter().enumerate() {
        if id != id_think {
            continue;
        }
        while j < ends.len() && ends[j] <= t {
            j += 1;
        }
        if j >= ends.len() {
            return Err(format!("the <think> at {t} has no <|im_end|> after it"));
        }
        spans.push((t + 1, ends[j] + 1));
    }
    Ok((ids, spans))
}