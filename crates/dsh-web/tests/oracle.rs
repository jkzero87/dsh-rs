//! Oracle comparison: the Rust pipeline vs the frozen output of the real web_fetch plugin
//! (`tools/web_oracle.mjs` over `scratch/web/pages`). Ignored by default because it needs the
//! frozen corpus; run with:
//!
//! ```text
//! cargo test --release -p dsh-web --test oracle -- --ignored
//! ```
//!
//! Prints `compared`, `identical`, and the first difference with 80 characters of context.

use std::fs;

#[test]
#[ignore]
fn oracle_corpus() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let pages = format!("{root}/scratch/web/pages");
    let jsonl = fs::read_to_string(format!("{root}/scratch/web/oracle.jsonl"))
        .expect("scratch/web/oracle.jsonl — run tools/web_oracle.mjs first");

    let mut compared = 0usize;
    let mut identical = 0usize;
    let mut first_diff: Option<String> = None;

    for line in jsonl.lines().filter(|l| !l.trim().is_empty()) {
        let case: serde_json::Value = serde_json::from_str(line).expect("oracle.jsonl line");
        let file = case["file"].as_str().expect("file");
        let query = case["query"].as_str();
        let exp_text = case["text"].as_str().expect("text");
        let exp_mode = case["mode"].as_str().expect("mode");
        let exp_omitted = case["omitted"].as_u64().expect("omitted") as usize;
        let exp_total = case["total"].as_u64().expect("total") as usize;

        let nn = &file[..file.len() - ".html".len()];
        let meta: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(format!("{pages}/{nn}.json")).unwrap())
                .expect("page meta");
        let kind = meta["kind"].as_str().expect("kind");
        let content = fs::read_to_string(format!("{pages}/{file}"))
            .unwrap_or_else(|e| panic!("read {file}: {e}"));

        let got = dsh_web::process_body(kind, &content, query);
        compared += 1;

        let mut diff = None;
        if got.text != exp_text {
            diff = Some(text_diff(file, query, &got.text, exp_text));
        } else if got.mode.as_str() != exp_mode {
            diff = Some(format!("{file} q={query:?}: mode got {} want {exp_mode}", got.mode.as_str()));
        } else if got.omitted != exp_omitted || got.total != exp_total {
            diff = Some(format!(
                "{file} q={query:?}: counters got {}/{}, omitted/total got {}/{}, want {}/{}/{}",
                got.mode.as_str(), got.text.len(), exp_mode, got.omitted, got.total, exp_omitted, exp_total
            ));
        }

        if diff.is_none() {
            identical += 1;
        } else if first_diff.is_none() {
            first_diff = diff;
        }
    }

    println!("compared={compared} identical={identical}");
    if let Some(d) = &first_diff {
        println!("first diff: {d}");
    }
    assert_eq!(
        compared, identical,
        "{} case(s) differ from the oracle",
        compared - identical
    );
}

/// First differing character with 80 characters of context on both sides.
fn text_diff(file: &str, query: Option<&str>, got: &str, want: &str) -> String {
    let gc: Vec<char> = got.chars().collect();
    let wc: Vec<char> = want.chars().collect();
    let n = gc.len().min(wc.len());
    let pos = (0..n).position(|i| gc[i] != wc[i]).unwrap_or(n);
    let ctx = 80usize;
    let from = pos.saturating_sub(ctx);
    let g: String = gc[from..(pos + ctx).min(gc.len())].iter().collect();
    let w: String = wc[from..(pos + ctx).min(wc.len())].iter().collect();
    format!(
        "{file} q={query:?}: text differs at UTF-16-ish char {pos} (len got {} want {})\n  got : {g:?}\n  want: {w:?}",
        gc.len(),
        wc.len()
    )
}
