//! Measure how often the text-copy drafter ([`engine_core::lookup::Lookup`]) is right on real sessions.
//!
//! Usage: cargo run --release -p engine-core --example lookup_stats -- FILE.jsonl [FILE.jsonl ...]
//!
//! Each line of a file has "ids" (the token ids) and "spans" (the pieces the model wrote, [start, end) with the end
//! exclusive). For each span: the history is every id before the span's start, appended once in order; then at each
//! step the drafter proposes (max 7), the leading proposals that equal the real next tokens are counted as right
//! (never compared past the span's end), and 1 + that many real tokens are appended (never past the span's end); the
//! loop repeats to the span's end. One table is printed, a row per match-length group, then the totals. This measures
//! hits, not speed.

use std::io::BufRead;
use std::time::Instant;

use engine_core::lookup::Lookup;

/// The proposal cap the measurement uses at every step.
const MAX_PROPOSE: usize = 7;

const GROUP_NAMES: [&str; 5] = ["0", "3-4", "5-7", "8-15", "16-32"];

/// One match-length group's accumulated counts.
#[derive(Default)]
struct Group {
    steps: u64,
    proposed: u64,
    right: u64,
    zero_right: u64,
}

/// The group a match length falls in: 0, then 3-4, 5-7, 8-15, 16-32. A proposal is 0 or at least MIN_MATCH (3) and
/// at most MAX_MATCH (32), so these cover every value propose returns.
fn group_of(m: usize) -> usize {
    if m == 0 {
        0
    } else if m <= 4 {
        1
    } else if m <= 7 {
        2
    } else if m <= 15 {
        3
    } else {
        4
    }
}

fn die(msg: &str) -> ! {
    eprintln!("lookup_stats: {msg}");
    std::process::exit(1);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        die("usage: lookup_stats FILE.jsonl [FILE.jsonl ...]");
    }

    let mut groups: [Group; 5] = std::array::from_fn(|_| Group::default());
    let mut written_total: u64 = 0;
    let mut right_total: u64 = 0;
    let mut propose_ns: u128 = 0;
    let mut append_ns: u128 = 0;
    let mut n_propose: u64 = 0;
    let mut n_appended: u64 = 0;
    let mut out: Vec<i32> = Vec::new();

    for path in &args {
        let file = std::fs::File::open(path).unwrap_or_else(|e| die(&format!("{path}: {e}")));
        let reader = std::io::BufReader::new(file);
        for (ln, line) in reader.lines().enumerate() {
            let line = line.unwrap_or_else(|e| die(&format!("{path}:{}: {e}", ln + 1)));
            if line.trim().is_empty() {
                continue;
            }
            let v: serde_json::Value =
                serde_json::from_str(&line).unwrap_or_else(|e| die(&format!("{path}:{}: {e}", ln + 1)));
            let ids: Vec<i32> = v["ids"]
                .as_array()
                .unwrap_or_else(|| die(&format!("{path}:{}: no ids", ln + 1)))
                .iter()
                .map(|x| x.as_i64().unwrap_or(0) as i32)
                .collect();
            let spans = v["spans"].as_array().unwrap_or_else(|| die(&format!("{path}:{}: no spans", ln + 1)));
            for sp in spans {
                let s = sp[0].as_u64().unwrap_or(0) as usize;
                let e = sp[1].as_u64().unwrap_or(0) as usize;
                if e > ids.len() {
                    die(&format!("{path}:{}: span end {e} past {} ids", ln + 1, ids.len()));
                }
                written_total += (e - s) as u64;
                // The history is every id before the span's start, appended once in order.
                let mut lookup = Lookup::new();
                lookup.append(&ids[..s]);
                let mut pos = s;
                while pos < e {
                    let t0 = Instant::now();
                    let m = lookup.propose(MAX_PROPOSE, &mut out);
                    propose_ns += t0.elapsed().as_nanos();
                    n_propose += 1;
                    let proposed_now = out.len();
                    // The leading proposals that equal the real next tokens, until the first miss or the span's end.
                    let mut right = 0;
                    while right < proposed_now && pos + right < e && out[right] == ids[pos + right] {
                        right += 1;
                    }
                    // Append 1 + that many real tokens, never past the span's end.
                    let take = (1 + right).min(e - pos);
                    let t0 = Instant::now();
                    lookup.append(&ids[pos..pos + take]);
                    append_ns += t0.elapsed().as_nanos();
                    n_appended += take as u64;
                    pos += take;
                    let g = group_of(m);
                    groups[g].steps += 1;
                    groups[g].proposed += proposed_now as u64;
                    groups[g].right += right as u64;
                    if right == 0 {
                        groups[g].zero_right += 1;
                    }
                    right_total += right as u64;
                }
            }
        }
    }

    println!("{:<7}{:>10}{:>11}{:>8}{:>15}{:>12}{:>12}", "group", "steps", "proposed", "right", "right/proposed", "right/step", "zero-right");
    for (i, name) in GROUP_NAMES.iter().enumerate() {
        let g = &groups[i];
        let rp = if g.proposed > 0 { g.right as f64 / g.proposed as f64 * 100.0 } else { 0.0 };
        let rps = if g.steps > 0 { g.right as f64 / g.steps as f64 } else { 0.0 };
        println!("{:<7}{:>10}{:>11}{:>8}{:>14.1}%{:>12.2}{:>12}", name, g.steps, g.proposed, g.right, rp, rps, g.zero_right);
    }
    println!();
    println!("total written tokens: {written_total}");
    let share = if written_total > 0 { right_total as f64 / written_total as f64 * 100.0 } else { 0.0 };
    println!("share from right proposals: {right_total} of {written_total} = {share:.1}%");
    let per_propose = if n_propose > 0 { propose_ns as f64 / 1000.0 / n_propose as f64 } else { 0.0 };
    println!("mean microseconds per propose: {per_propose:.2}");
    let per_appended = if n_appended > 0 { append_ns as f64 / 1000.0 / n_appended as f64 } else { 0.0 };
    println!("mean microseconds per appended token: {per_appended:.2}");
}