//! E4a: the 63 recorded Basalt requests are the spec. Every `NNN.req.json` in
//! `scratch/e4/rec` must produce exactly `NNN.stdin` from `engine_wire::gent`.
//!
//! Ignored because it reads the recordings:
//!   cargo test --release -p engine-wire --test recorded -- --ignored

use std::fs;
use std::path::{Path, PathBuf};

fn rec_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scratch/e4/rec")
}

/// Print bytes with escapes: printable ASCII as-is, \n \r \t named, the rest
/// as \xNN.
fn escape(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &b in bytes {
        match b {
            b'\n' => s.push_str("\\n"),
            b'\r' => s.push_str("\\r"),
            b'\t' => s.push_str("\\t"),
            0x20..=0x7e => s.push(b as char),
            _ => s.push_str(&format!("\\x{b:02x}")),
        }
    }
    s
}

/// Up to 80 bytes centred on `off` (40 before, 40 after), clamped.
fn window(bytes: &[u8], off: usize) -> &[u8] {
    let start = off.saturating_sub(40);
    let end = (start + 80).min(bytes.len());
    &bytes[start..end]
}

#[test]
#[ignore]
fn recorded_gent() {
    let dir = rec_dir();
    let mut paths: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|x| x.to_str())
                .is_some_and(|s| s.ends_with(".req.json"))
        })
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no recordings in {}", dir.display());

    let cfg = engine_wire::RECORDED_SERVER;
    let mut compared = 0usize;
    let mut identical = 0usize;
    let mut first: Option<(usize, usize, Vec<u8>, Vec<u8>)> = None;
    for path in paths {
        let name = path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_end_matches(".req.json")
            .to_string();
        let request: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap())
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let expected = fs::read(dir.join(format!("{name}.stdin")))
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let got = engine_wire::gent(&request, &cfg);
        compared += 1;
        if got == expected {
            identical += 1;
        } else if first.is_none() {
            let min = got.len().min(expected.len());
            let off = (0..min).find(|&i| got[i] != expected[i]).unwrap_or(min);
            first = Some((name.parse().unwrap(), off, expected, got));
        }
    }
    println!("requests compared: {compared}");
    println!("identical: {identical}");
    match first {
        None => println!("all {compared} requests identical to the recordings"),
        Some((n, off, exp, got)) => {
            println!("first difference: request {n:03}, byte offset {off}");
            println!("  expected ({} bytes): {}", exp.len(), escape(window(&exp, off)));
            println!("  got      ({} bytes): {}", got.len(), escape(window(&got, off)));
        }
    }
    assert_eq!(
        identical, compared,
        "{} of {compared} requests differ; see the first difference above",
        compared - identical
    );
}