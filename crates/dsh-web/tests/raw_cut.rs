//! The 2026-12-21 audit: `dsh-web fetch` returned 99,560 characters for one
//! JSON page (a GitHub API URL), because raw JSON was only cut at the
//! 800,000-character source cap. In raw mode the text is now cut to 10,500
//! characters at a character boundary, then one marker line. `lib.rs` is
//! untouched — these tests run the `dsh-web` binary against a local HTTP
//! server, so they see exactly what the CLI prints.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::thread;

const MARKER: &str = "[... JSON cut at 10500 characters; ask for a narrower URL]";

/// Serve `content_type`/`body` on a local port; returns the URL.
fn serve(content_type: &str, body: &[u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let content_type = content_type.to_string();
    let body = body.to_vec();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.expect("accept");
            // Read the request head (a GET fits the buffer; no body to skip).
            let mut buf = [0u8; 4096];
            let mut used = 0;
            while used < buf.len() {
                let n = stream.read(&mut buf[used..]).expect("read request");
                if n == 0 {
                    break;
                }
                used += n;
                if buf[..used]
                    .windows(4)
                    .any(|w| w == b"\r\n\r\n")
                {
                    break;
                }
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).expect("write head");
            stream.write_all(&body).expect("write body");
            let _ = stream.flush();
        }
    });
    format!("http://127.0.0.1:{port}/data.json")
}

fn fetch(url: &str) -> (String, String, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_dsh-web"))
        .args(["fetch", url])
        .output()
        .expect("run dsh-web");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

/// The text before the marker line: the cut JSON plus its trailing newline.
fn cut_of(stdout: &str) -> &str {
    let marker_at = stdout.find(MARKER).expect("the marker line");
    let before = &stdout[..marker_at];
    assert!(before.ends_with('\n'), "the marker sits on its own line");
    &before[..before.len() - 1]
}

#[test]
fn raw_json_is_cut_to_10500_characters_with_the_marker() {
    // ~60k characters of JSON, well over the cap.
    let mut json = String::from("{\"items\":[");
    for i in 0..3_000 {
        if i > 0 {
            json.push(',');
        }
        json.push_str(&format!("{{\"id\":{i},\"name\":\"item {i}\"}}"));
    }
    json.push_str("]}");
    assert!(json.chars().count() > 10_500);

    let url = serve("application/json", json.as_bytes());
    let (stdout, stderr, code) = fetch(&url);
    assert_eq!(code, Some(0), "fetch succeeded: {stderr}");

    let cut = cut_of(&stdout);
    let expected: String = json.chars().take(10_500).collect();
    assert_eq!(cut.chars().count(), 10_500, "the cut is 10,500 characters");
    assert_eq!(cut, expected, "the cut is the JSON's first 10,500 characters");
    assert!(stdout.contains("[web_fetch]"), "the render line is still there");
}

#[test]
fn the_cut_lands_on_a_character_boundary() {
    // 10,497 ASCII characters, then "é" (2 bytes each): byte 10,500 falls
    // inside the second "é", so a byte cut would panic or split a character.
    let mut json = String::from("{\"t\":\"");
    json.push_str(&"a".repeat(10_491));
    json.push_str(&"é".repeat(5_000));
    json.push_str("\"}");
    let boundary_byte = 10_500;
    assert!(
        !json.is_char_boundary(boundary_byte),
        "the test must put byte 10,500 inside a character"
    );

    let url = serve("application/json", json.as_bytes());
    let (stdout, stderr, code) = fetch(&url);
    assert_eq!(code, Some(0), "fetch succeeded: {stderr}");

    let cut = cut_of(&stdout);
    let expected: String = json.chars().take(10_500).collect();
    assert_eq!(cut.chars().count(), 10_500);
    assert_eq!(cut, expected, "the cut ends exactly on a character boundary");
    assert!(cut.ends_with('é'), "the last kept character is whole");
}

#[test]
fn json_under_the_cap_passes_through_without_the_marker() {
    let json = "{\"small\":true}";
    let url = serve("application/json", json.as_bytes());
    let (stdout, stderr, code) = fetch(&url);
    assert_eq!(code, Some(0), "fetch succeeded: {stderr}");
    assert!(
        stdout.starts_with(json),
        "the small JSON passes through unchanged: {stdout}"
    );
    assert!(!stdout.contains(MARKER), "no marker for a small JSON");
}