//! E6d: `images` decodes the request's images in render order — only data:
//! URLs with base64, a small decoder of its own; `validate` runs it, so a bad
//! image answers 400; the PROMPT line carries the image keys.

use serde_json::{json, Value};

/// A user message whose content list holds one image_url part per source.
fn image_request(sources: &[&str]) -> Value {
    let parts: Vec<Value> = sources
        .iter()
        .map(|s| json!({"type": "image_url", "image_url": s}))
        .collect();
    json!({"messages": [{"role": "user", "content": parts}]})
}

/// base64 with 0, 1 and 2 padding characters: QUJD -> ABC, QUI= -> AB,
/// QQ== -> A, all in render order.
#[test]
fn base64_padding() {
    let req = image_request(&[
        "data:image/png;base64,QUJD",
        "data:image/png;base64,QUI=",
        "data:image/png;base64,QQ==",
    ]);
    let got = engine_wire::images(&req).expect("valid data: URLs");
    assert_eq!(got, vec![b"ABC".to_vec(), b"AB".to_vec(), b"A".to_vec()]);
}

/// One bad input: a character outside the alphabet.
#[test]
fn bad_base64_is_an_error() {
    let req = image_request(&["data:image/png;base64,QU*D"]);
    let e = engine_wire::images(&req).expect_err("a bad base64 must error");
    assert!(e.contains("image"), "the error names the image: {e}");
    assert!(e.contains("base64"), "the error says base64: {e}");
}

/// Anything that is not a data: URL with base64 data is an error that says
/// so: an http:// URL, a data: URL without the base64 parameter.
#[test]
fn non_base64_sources_are_errors() {
    let req = image_request(&["http://example.com/a.png"]);
    let e = engine_wire::images(&req).expect_err("an http:// URL must error");
    assert!(e.contains("image"), "the error names the image: {e}");
    assert!(
        e.contains("http://example.com/a.png"),
        "the error carries the source: {e}"
    );
    let req = image_request(&["data:image/png,QUJD"]);
    let e = engine_wire::images(&req).expect_err("a data: URL without base64 must error");
    assert!(e.contains("base64"), "the error says base64: {e}");
}

/// validate runs images too: a bad image answers 400 like any other bad
/// field, and a valid data: URL passes.
#[test]
fn validate_rejects_a_bad_image() {
    let bad = image_request(&["http://example.com/a.png"]);
    assert!(
        engine_wire::validate(&bad, &engine_wire::ORACLE_SERVER).is_err(),
        "a bad image must fail validate"
    );
    let good = image_request(&["data:image/png;base64,QUJD"]);
    engine_wire::validate(&good, &engine_wire::ORACLE_SERVER)
        .expect("a valid data: URL passes validate");
}

/// The PROMPT line carries the image keys when there are any: " images=k1,k2"
/// after the header words; the body holds one vision segment per image and
/// its length matches the line. Without keys, no images= word.
#[test]
fn prompt_line_carries_image_keys() {
    let req = image_request(&[
        "data:image/png;base64,QUJD",
        "data:image/png;base64,QUI=",
    ]);
    let keys: Vec<String> = ["k1", "k2"].iter().map(|s| s.to_string()).collect();
    let cmd = String::from_utf8(engine_wire::prompt_cmd(&req, &engine_wire::ORACLE_SERVER, &keys))
        .expect("the command is UTF-8");
    let (line, body) = cmd.split_once('\n').expect("a line and a body");
    assert!(line.contains(" images=k1,k2"), "the keys are on the line: {line}");
    assert_eq!(
        body.matches("<|vision_start|><|image_pad|><|vision_end|>").count(),
        2,
        "one vision segment per image: {body}"
    );
    let nbytes: usize = line["PROMPT ".len()..]
        .split_whitespace()
        .next()
        .expect("the length is the first word")
        .parse()
        .expect("the length is a number");
    assert_eq!(nbytes, body.len(), "the line's length is the body's");
    // Without keys: no images= word, the same body.
    let cmd =
        String::from_utf8(engine_wire::prompt_cmd(&req, &engine_wire::ORACLE_SERVER, &[]))
            .expect("the command is UTF-8");
    let (line, body2) = cmd.split_once('\n').expect("a line and a body");
    assert!(!line.contains("images="), "no keys, no images= word: {line}");
    assert_eq!(body, body2, "the body does not change with the keys");
}