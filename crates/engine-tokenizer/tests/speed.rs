//! STEP 5's Rust half: encode speed on req-E.json, segments already built, release build, 50 runs, median ms.
//! Cold runs clear the piece memo first (loading the vocabulary is not counted); warm runs reuse it.
//! Also reports the vocabulary load time and the process's peak memory. Ignored by default; run it, then
//! run scratch/e2/py_speed.py on the segment file this test writes, so both sides encode the same segments:
//!
//!   cargo test --release -p engine-tokenizer --test speed -- --ignored speed_req_e --nocapture
//!   ~/engines/basalt-0.9.0/.venv/bin/python scratch/e2/py_speed.py ~/engines/basalt-0.9.0 \
//!     scratch/e2/req-E-segments.json scratch/e2/tok

use engine_tokenizer::Tokenizer;

fn median_ms(samples: &mut [f64]) -> f64 {
    samples.sort_by(|a, b| a.total_cmp(b));
    let n = samples.len();
    (samples[n / 2 - 1] + samples[n / 2]) / 2.0 * 1e3
}

fn peak_memory_kib() -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .map(str::to_string)
}

const RUNS: usize = 50;

#[test]
#[ignore]
fn speed_req_e() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tok_dir = root.join("scratch/e2/tok");
    let req = root.join("scratch/engine-ab/req-E.json");

    // The vocabulary load time, counted once and reported on its own.
    let t = std::time::Instant::now();
    let mut tok = Tokenizer::load(&tok_dir).expect("load the real vocabulary");
    let load_ms = t.elapsed().as_secs_f64() * 1e3;

    // Segments built once, then encoded again and again: "segments already built".
    let text = std::fs::read_to_string(&req).expect("read req-E.json");
    let body: serde_json::Value = serde_json::from_str(&text).expect("req-E.json is valid JSON");
    let segs = engine_prompt::render(&body).expect("render succeeds");
    let bytes: usize = segs.iter().map(|s| s.text.len()).sum();

    // The same segments for the Python side, so the two encode one to one.
    let pairs: Vec<(String, bool)> = segs.iter().map(|s| (s.text.to_string(), s.special)).collect();
    let dump = serde_json::to_string(&pairs).expect("segments serialize");
    std::fs::write(root.join("scratch/e2/req-E-segments.json"), dump).expect("write segments");

    let mut cold: Vec<f64> = Vec::with_capacity(RUNS);
    let mut warm: Vec<f64> = Vec::with_capacity(RUNS);
    let mut ids = Vec::new();
    for _ in 0..RUNS {
        let t = std::time::Instant::now();
        tok.clear_memo();
        ids = tok
            .encode(segs.iter().map(|s| (&*s.text, s.special)))
            .into_iter()
            .collect();
        cold.push(t.elapsed().as_secs_f64());
    }
    for _ in 0..RUNS {
        let t = std::time::Instant::now();
        ids = tok
            .encode(segs.iter().map(|s| (&*s.text, s.special)))
            .into_iter()
            .collect();
        warm.push(t.elapsed().as_secs_f64());
    }

    println!("segments: {} ({} bytes), tokens: {}", segs.len(), bytes, ids.len());
    println!("vocabulary load: {:.1} ms", load_ms);
    println!("cold median: {:.3} ms over {RUNS} runs", median_ms(&mut cold));
    println!("warm median: {:.3} ms over {RUNS} runs", median_ms(&mut warm));
    println!("peak memory: {}", peak_memory_kib().unwrap_or_else(|| "?".into()));
}
