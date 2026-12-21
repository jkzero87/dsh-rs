//! Speed bench (piece W1): the 120 oracle cases through `process_body`, timed.
//!
//! Usage: `cargo run --release -p dsh-web --example bench_corpus [iterations]`
//!
//! Pages are read once, outside the timed loop; the timed loop runs the extraction only
//! (same work as the node bench in scratch/web/bench_corpus.mjs). The first iteration also
//! checks every result against scratch/web/oracle.jsonl, so the bench measures the same
//! work the oracle test verified.

use std::time::Instant;

struct Case {
    file: String,
    query: Option<String>,
    kind: String,
    exp_text: String,
    exp_mode: String,
    exp_omitted: usize,
    exp_total: usize,
}

fn main() {
    let root = std::env::var("DSH_WEB_CORPUS")
        .unwrap_or_else(|_| "/home/jkzero/dsh-rs/scratch/web".to_string());
    let iters: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let jsonl = std::fs::read_to_string(format!("{root}/oracle.jsonl")).expect("oracle.jsonl");

    let mut cases = Vec::new();
    let mut contents = Vec::new();
    for line in jsonl.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).expect("case json");
        let file = v["file"].as_str().expect("file").to_string();
        let nn = file.strip_suffix(".html").expect("NN.html").to_string();
        let pv: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(format!("{root}/pages/{nn}.json")).expect("NN.json"),
        )
        .expect("page json");
        cases.push(Case {
            kind: pv["kind"].as_str().expect("kind").to_string(),
            query: v
                .get("query")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            file: file.clone(),
            exp_text: v["text"].as_str().expect("text").to_string(),
            exp_mode: v["mode"].as_str().expect("mode").to_string(),
            exp_omitted: v["omitted"].as_u64().expect("omitted") as usize,
            exp_total: v["total"].as_u64().expect("total") as usize,
        });
        contents.push(std::fs::read_to_string(format!("{root}/pages/{file}")).expect("page html"));
    }

    let mut mismatches = 0usize;
    let mut times = Vec::with_capacity(iters);
    for it in 0..iters {
        let t0 = Instant::now();
        for (c, content) in cases.iter().zip(&contents) {
            let got = dsh_web::process_body(&c.kind, content, c.query.as_deref());
            if it == 0
                && (got.text != c.exp_text
                    || got.mode.as_str() != c.exp_mode
                    || got.omitted != c.exp_omitted
                    || got.total != c.exp_total)
            {
                mismatches += 1;
                eprintln!("MISMATCH {} q={:?}", c.file, c.query);
            }
        }
        times.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    let median = times[times.len() / 2];
    println!(
        "{{\"side\":\"rust\",\"cases\":{},\"iters\":{},\"mismatches\":{},\"min_ms\":{:.1},\"median_ms\":{:.1}}}",
        cases.len(),
        iters,
        mismatches,
        times[0],
        median
    );
}