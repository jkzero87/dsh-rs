//! --word-bias at the driver: the list is checked at startup against the
//! engine's vocabulary (the INFO line's `logit_bias=` word), a request that
//! thinks carries it on its BGEN as `logit_bias=`, and a request with effort
//! off does not. The engine is the stdlib-only fixture
//! tests/fixtures/word_bias_engine.py: it reports the vocabulary, holds one
//! prompt and answers every BGEN with a one-token run. Not ignored: the engine
//! is a fixed script, not a recording.

use engine_server::Driver;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

fn workspace(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// DSH_TOKENIZER_DIR for the whole test binary, set once (the Driver loads the
/// tokenizer from it at spawn).
fn set_tokenizer_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        std::env::set_var("DSH_TOKENIZER_DIR", workspace("assets/qwen4-tokenizer"));
    });
}

/// Spawn the word-bias fixture with its stdin log.
fn spawn_engine(stdin_log: &Path) -> Driver {
    let cmd = vec![
        "python3".to_string(),
        fixture("word_bias_engine.py").display().to_string(),
        "--stdin-log".to_string(),
        stdin_log.display().to_string(),
    ];
    Driver::spawn(&cmd).unwrap_or_else(|e| panic!("cannot spawn the word-bias engine: {e}"))
}

/// A few of the 18 checked forms (tools/word-bias.example), all inside the
/// fixture's vocabulary.
const LIST: &str = "50821:-4,32645:-4,3404:-4";

fn request(effort: Option<&str>) -> serde_json::Value {
    let mut req = serde_json::json!({
        "model": "fake",
        "messages": [{"role": "user", "content": "hi"}],
        "stream": true,
        "max_tokens": 100,
    });
    if let Some(e) = effort {
        req["reasoning_effort"] = serde_json::json!(e);
    }
    req
}

/// The BGEN lines of the stdin log, in order, once at least `n_blocks` requests
/// have closed (a PFREE each). The fixture logs command lines only, so the scan
/// is line-based.
fn bgen_lines(path: &Path, n_blocks: usize) -> Vec<String> {
    for _ in 0..15_000 {
        let data = fs::read(path).unwrap_or_default();
        let lines: Vec<String> = String::from_utf8_lossy(&data)
            .lines()
            .map(str::to_string)
            .collect();
        if lines.iter().filter(|l| l.starts_with("PFREE")).count() >= n_blocks {
            return lines.into_iter().filter(|l| l.starts_with("BGEN ")).collect();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the engine never logged the PFREE that closes the request");
}

/// A list Basalt's parser refuses is refused at the start, with its text: a
/// missing ':', and an id outside the vocabulary.
#[test]
fn a_bad_list_is_refused_at_the_start() {
    set_tokenizer_env();
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("word-bias-bad.log");
    let _ = fs::remove_file(&log);
    let driver = spawn_engine(&log);
    // No ':' between the id and the value.
    let e = driver.set_word_bias("50821").unwrap_err();
    assert!(
        e.to_string().contains("logit_bias id outside the vocabulary, repeated, or missing ':'"),
        "{e}"
    );
    // An id past the fixture's vocabulary (248320).
    let e = driver.set_word_bias("999999:-4").unwrap_err();
    assert!(
        e.to_string().contains("logit_bias id outside the vocabulary, repeated, or missing ':'"),
        "{e}"
    );
    // A value out of range.
    let e = driver.set_word_bias("5:-101").unwrap_err();
    assert!(e.to_string().contains("invalid logit_bias value (expected -100..100)"), "{e}");
    // The checked list is accepted and returns its pairs.
    let pairs = driver.set_word_bias(LIST).expect("the checked list is valid");
    assert_eq!(pairs.len(), 3);
    assert_eq!(pairs[0], (50821u32, "-4".to_string()));
}

/// A thinking request's BGEN carries the list as logit_bias; a request with
/// effort off sends the bytes it always sent (no key). The two requests run on
/// their own engine and log, so the thinking request's passes (a thought that
/// closes runs twice) cannot be confused with the effort-off one.
#[test]
fn a_thinking_request_carries_the_bias_effort_off_does_not() {
    set_tokenizer_env();
    // The thinking request: every BGEN of its run carries the bias.
    let log = Path::new(env!("CARGO_TARGET_TMPDIR")).join("word-bias-carry.log");
    let _ = fs::remove_file(&log);
    let mut driver = spawn_engine(&log);
    driver.set_word_bias(LIST).expect("the checked list is valid");
    driver.chat(&request(None)).expect("the thinking request completes");
    let bgens = bgen_lines(&log, 1);
    assert!(!bgens.is_empty(), "the thinking request sent a BGEN");
    for b in &bgens {
        assert!(
            b.contains(&format!(" logit_bias={LIST}")),
            "the thinking request's BGEN carries the bias: {b}"
        );
    }
    // Effort off: the reply is plain text, no bias on its BGEN.
    let log2 = Path::new(env!("CARGO_TARGET_TMPDIR")).join("word-bias-carry-off.log");
    let _ = fs::remove_file(&log2);
    let mut driver2 = spawn_engine(&log2);
    driver2.set_word_bias(LIST).expect("the checked list is valid");
    driver2.chat(&request(Some("off"))).expect("the effort-off request completes");
    let bgens2 = bgen_lines(&log2, 1);
    assert_eq!(bgens2.len(), 1, "the effort-off request sent one BGEN: {bgens2:?}");
    assert!(
        !bgens2[0].contains("logit_bias"),
        "the effort-off request's BGEN carries no bias: {}",
        bgens2[0]
    );
}