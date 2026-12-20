//! Tests (b), (c), (d) and (e) of piece E2: the crate against the oracle on real data. All are #[ignore]
//! because they need files and the Python oracle; run them with the environment below, from the repo root:
//!
//!   TOK_DIR=scratch/e2/tok TOK_IN=scratch/e1/real-expected.jsonl \
//!   TOK_EXPECTED=scratch/e2/real-ids.jsonl \
//!     cargo test --release -p engine-tokenizer --test real -- --ignored real_segments --nocapture
//!
//!   TOK_DIR=scratch/e2/tok TOK_IN=scratch/e2/fuzz.jsonl \
//!   TOK_EXPECTED=scratch/e2/fuzz-ids.jsonl \
//!     cargo test --release -p engine-tokenizer --test real -- --ignored fuzz_segments --nocapture
//!
//!   TOK_DIR=scratch/e2/tok TOK_BYTES=scratch/e2/bytes.txt \
//!     cargo test --release -p engine-tokenizer --test real -- --ignored token_bytes_all --nocapture
//!
//!   cargo test --release -p engine-tokenizer --test real -- --ignored real_counts --nocapture
//!
//! The expected files come from tools/token_oracle.py (encode / bytes) on scratch/e2/tok, the vocabulary
//! extracted from the real model directory. If one of these tests fails, the cause is in the crate, never
//! in the expected data.

use engine_tokenizer::Tokenizer;

/// Resolve a path from the environment: absolute paths stay, relative ones are taken from the
/// workspace root (cargo runs tests with the crate directory as the working directory).
fn resolve(p: &str) -> std::path::PathBuf {
    let path = std::path::Path::new(p);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(path)
    }
}

/// Read one JSONL file into lines.
fn lines_of(path: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    text.lines().map(str::to_string).collect()
}

/// The segments of one input line, as (text, special) pairs.
fn segments_of(line: &str) -> Vec<(String, bool)> {
    let v: serde_json::Value =
        serde_json::from_str(line).unwrap_or_else(|e| panic!("input line is valid JSON: {e}"));
    v.get("segments")
        .and_then(|s| s.as_array())
        .unwrap_or_else(|| panic!("input line has a segments array"))
        .iter()
        .map(|seg| {
            let a = seg.as_array().unwrap_or_else(|| panic!("segment is a [text, special] pair"));
            (
                a[0].as_str().unwrap_or_else(|| panic!("segment text is a string")).to_string(),
                a[1].as_bool().unwrap_or_else(|| panic!("segment special is a bool")),
            )
        })
        .collect()
}

/// Tests (b) and (c): encode every line of TOK_IN and compare the ids with TOK_EXPECTED, line by line.
/// Prints the lines compared, the total tokens and the first difference.
fn check_ids_file(label: &str) {
    let dir = resolve(
        &std::env::var("TOK_DIR").unwrap_or_else(|_| panic!("{label}: TOK_DIR not set")),
    );
    let input = resolve(
        &std::env::var("TOK_IN").unwrap_or_else(|_| panic!("{label}: TOK_IN not set")),
    );
    let expected = resolve(
        &std::env::var("TOK_EXPECTED")
            .unwrap_or_else(|_| panic!("{label}: TOK_EXPECTED not set")),
    );
    let mut tok = Tokenizer::load(&dir).unwrap_or_else(|e| panic!("load {}: {e}", dir.display()));

    let ins = lines_of(&input);
    let exps = lines_of(&expected);
    assert_eq!(ins.len(), exps.len(), "{label}: input and expected files have the same line count");

    let mut total_tokens = 0usize;
    let mut total_expected = 0usize;
    for (n, (line, expline)) in ins.iter().zip(exps.iter()).enumerate() {
        let segs = segments_of(line);
        let owned: Vec<(String, bool)> = segs;
        let refs: Vec<(&str, bool)> = owned.iter().map(|(t, s)| (t.as_str(), *s)).collect();
        let ids = tok.encode(refs.into_iter());

        let exp: Vec<u32> = serde_json::from_str::<serde_json::Value>(expline)
            .unwrap_or_else(|e| panic!("expected line {} is valid JSON: {e}", n + 1))
            .get("ids")
            .and_then(|v| serde_json::from_value::<Vec<u32>>(v.clone()).ok())
            .unwrap_or_else(|| panic!("expected line {} has an ids array", n + 1));

        total_tokens += ids.len();
        total_expected += exp.len();
        if ids != exp {
            let at = (0..ids.len().min(exp.len()))
                .position(|i| ids[i] != exp[i])
                .unwrap_or_else(|| ids.len().min(exp.len()));
            let got = ids.get(at).copied().unwrap_or(u32::MAX);
            let want = exp.get(at).copied().unwrap_or(u32::MAX);
            panic!(
                "{label}: line {} differs at position {}: crate gave {}, oracle gave {} \
                 (lengths {}, {}); first difference after {} lines, {} tokens so far",
                n + 1,
                at,
                got,
                want,
                ids.len(),
                exp.len(),
                n,
                total_tokens,
            );
        }
    }
    println!(
        "{label}: {} lines compared, {} tokens from the crate, {} from the oracle, all equal",
        ins.len(),
        total_tokens,
        total_expected
    );
}

/// (b) The 130 real prompts of scratch/e1/real-expected.jsonl, already as segments.
#[test]
#[ignore]
fn real_segments() {
    check_ids_file("real_segments");
}

/// (c) The same test on the fixed-seed fuzz file: 20000 lines of random mixes.
#[test]
#[ignore]
fn fuzz_segments() {
    check_ids_file("fuzz_segments");
}

/// (d) token_bytes for every id equals the oracle's "bytes" output, one hex line per id.
#[test]
#[ignore]
fn token_bytes_all() {
    let dir = resolve(&std::env::var("TOK_DIR").unwrap_or_else(|_| panic!("TOK_DIR not set")));
    let bytes_file =
        resolve(&std::env::var("TOK_BYTES").unwrap_or_else(|_| panic!("TOK_BYTES not set")));
    let tok = Tokenizer::load(&dir).unwrap_or_else(|e| panic!("load {}: {e}", dir.display()));

    let exp = lines_of(&bytes_file);
    for (id, expline) in exp.iter().enumerate() {
        let mine = tok
            .token_bytes(id as u32)
            .map(|b| b.iter().map(|x| format!("{x:02x}")).collect::<String>())
            .unwrap_or_default();
        assert_eq!(
            mine, *expline,
            "token_bytes({id}) differs: crate {}, oracle {}",
            mine, expline
        );
    }
    println!("token_bytes_all: {} ids compared, all equal", exp.len());
}

/// (e) render plus encode on the two real request bodies gives exactly the counts the engine reported
/// on the GPU: 58494 for req-E.json and 48108 for req-S5.json.
#[test]
#[ignore]
fn real_counts() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (name, want) in [("req-E.json", 58494usize), ("req-S5.json", 48108)] {
        let path = root.join("scratch/engine-ab").join(name);
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
        let body: serde_json::Value =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name} is valid JSON: {e}"));
        let segs = engine_prompt::render(&body).expect("render succeeds");
        let mut tok =
            Tokenizer::load(root.join("scratch/e2/tok")).expect("load the real vocabulary");
        let ids: Vec<u32> = tok
            .encode(segs.iter().map(|s| (&*s.text, s.special)))
            .into_iter()
            .collect();
        assert_eq!(ids.len(), want, "{name}: token count");
        println!("real_counts: {name} -> {} tokens (expected {want})", ids.len());
    }
}
