//! Unit tests of the W2 search parsers, fully offline, on the raw responses saved under
//! scratch/web/search/ (STEP 2/3 of the W2 task).

use std::path::PathBuf;

use dsh_web::search::{
    merge_results, normalize_url, parse_bing_rss, parse_exa, parse_keenable, parse_parallel,
    WebResult,
};

fn saved(name: &str, i: usize) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join("scratch/web/search").join(name).join(format!("{i:02}.txt")))
        .unwrap_or_else(|e| panic!("read {name}/{i:02}.txt: {e}"))
}

fn saved_xml(name: &str, i: usize) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join("scratch/web/search").join(name).join(format!("{i:02}.xml")))
        .unwrap_or_else(|e| panic!("read {name}/{i:02}.xml: {e}"))
}

fn saved_html(name: &str, i: usize) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join("scratch/web/search").join(name).join(format!("{i:02}.html")))
        .unwrap_or_else(|e| panic!("read {name}/{i:02}.html: {e}"))
}

#[test]
fn bing_rss_parses_title_url_snippet() {
    // bing-rss 04.xml (hit query q04): 10 items, entity-encoded title present.
    let body = saved_xml("bing-rss", 4);
    let items = parse_bing_rss(&body).expect("bing-rss must parse");
    assert_eq!(items.len(), 10, "q04 returns 10 items");
    assert_eq!(items[0].title.as_deref(), Some("GitHub - anthropics/rattle"));
    assert!(items[0].url.starts_with("https://github.com/anthropics/rattle/"));
    assert!(items[0].snippet.as_deref().unwrap_or("").contains("Rattle"));
    // an item whose title is "RATTLE Definition &amp; Meaning - Merriam-Webster"
    let ent = items.iter().find(|it| it.url.contains("merriam-webster.com")).expect("merriam-webster item");
    assert_eq!(ent.title.as_deref(), Some("RATTLE Definition & Meaning - Merriam-Webster"));
    // every result has a real URL and a non-empty title
    for it in &items {
        assert!(it.url.starts_with("http"), "real URL: {}", it.url);
        assert!(it.title.as_deref().unwrap_or("").len() > 1);
    }
}

#[test]
fn exa_parses_title_url_snippet_from_sse() {
    let body = saved("exa", 0);
    let items = parse_exa(&body).expect("exa SSE must parse");
    assert!(!items.is_empty(), "exa must yield results");
    for it in &items {
        assert!(it.url.starts_with("http"), "real URL: {}", it.url);
        assert!(!it.title.as_deref().unwrap_or("").is_empty());
    }
    // first result is the ureq docs ConfigBuilder docs page
    assert!(items[0].url.contains("docs.rs"), "first exa result: {}", items[0].url);
}

#[test]
fn keenable_parses_title_url_snippet() {
    let body = saved("keenable", 0);
    let items = parse_keenable(&body).expect("keenable MCP must parse");
    assert!(!items.is_empty(), "keenable must yield results");
    for it in &items {
        assert!(it.url.starts_with("http"), "real URL: {}", it.url);
        assert!(!it.title.as_deref().unwrap_or("").is_empty());
    }
    assert!(items[0].url.contains("docs.rs"), "first keenable result: {}", items[0].url);
}

#[test]
fn parallel_parses_title_url_snippet() {
    let body = saved("parallel", 0);
    let items = parse_parallel(&body).expect("parallel MCP must parse");
    assert!(!items.is_empty(), "parallel must yield results");
    for it in &items {
        assert!(it.url.starts_with("http"), "real URL: {}", it.url);
        assert!(!it.title.as_deref().unwrap_or("").is_empty());
    }
    assert!(items[0].url.contains("docs.rs"), "first parallel result: {}", items[0].url);
}

#[test]
fn blocked_page_is_an_error_not_zero_results() {
    let captcha = saved_html("ddg", 0);
    for (name, parser) in [
        ("bing-rss", parse_bing_rss as fn(&str) -> Result<Vec<WebResult>, String>),
        ("exa", parse_exa as fn(&str) -> Result<Vec<WebResult>, String>),
        ("keenable", parse_keenable as fn(&str) -> Result<Vec<WebResult>, String>),
        ("parallel", parse_parallel as fn(&str) -> Result<Vec<WebResult>, String>),
    ] {
        let err = parser(&captcha).expect_err(&format!("{name} must reject the captcha page"));
        assert!(err.to_lowercase().contains("blocked") || err.to_lowercase().contains("unrecognized") || err.to_lowercase().contains("not"),
            "{name} gave a clear error: {err}");
    }
}

#[test]
fn empty_bing_channel_is_an_error_not_zero_results() {
    let body = saved_xml("bing-rss", 1); // empty <channel>, zero <item>
    let err = parse_bing_rss(&body).expect_err("empty Bing channel must be an error");
    assert!(err.to_lowercase().contains("no results"), "error: {err}");
}

#[test]
fn blocked_and_empty_mcp_bodies_are_errors() {
    assert!(parse_exa("<html>not a result</html>").is_err());
    assert!(parse_keenable("<html>not a result</html>").is_err());
    assert!(parse_parallel("<html>not a result</html>").is_err());
    assert!(parse_exa("").is_err());
    assert!(parse_keenable("").is_err());
    assert!(parse_parallel("").is_err());
}

#[test]
fn normalize_url_drops_scheme_www_query_trailing_slash() {
    let url = "https://www.example.com/path/to/page/?utm_source=x&a=1";
    assert_eq!(normalize_url(url).as_deref(), Some("example.com/path/to/page"));
    let bare = "https://example.com/";
    assert_eq!(normalize_url(bare).as_deref(), Some("example.com"));
    // an unknown host still normalizes; normalization never panics
    assert!(normalize_url("not a url").is_none());
}

fn wr(url: &str, title: &str) -> WebResult {
    WebResult { title: Some(title.to_string()), url: url.to_string(), snippet: None }
}

#[test]
fn merge_uses_rrf_and_one_entry_per_normalized_url() {
    // same normalized URL in both lists: one entry, score = 1/(60+1) + 1/(60+2)
    let a = vec![wr("https://example.com/x", "A"), wr("https://example.org/y", "A2")];
    let b = vec![wr("https://www.example.com/x/", "B (www)"), wr("https://example.com/a", "B2")];
    let merged = merge_results(&[a, b]);
    assert_eq!(merged.len(), 3, "one entry per normalized URL");
    let x = merged.iter().find(|m| m.url.contains("example.com/x")).expect("merged x");
    // rank 1 in both lists: score = 1/61 + 1/61
    assert!((x.score - (1.0 / 61.0 + 1.0 / 61.0)).abs() < 1e-9, "score: {}", x.score);
    // equal ranks: the first-seen entry wins the title
    assert_eq!(x.title.as_deref(), Some("A"));
    // order: x (0.0328) > y (0.0161) = a2 (0.0161)
    assert!(merged[0].score > merged[1].score && merged[1].score == merged[2].score);
}

#[test]
fn merge_dedupes_across_lists_by_normalized_url() {
    let a = vec![wr("https://www.docs.example.com/a/b/?x=1", "one")];
    let b = vec![wr("https://docs.example.com/a/b", "two")];
    let merged = merge_results(&[a, b]);
    assert_eq!(merged.len(), 1);
    assert!(merged[0].url.contains("docs.example.com/a/b"), "url: {}", merged[0].url);
}

#[test]
fn exa_rate_limit_notice_surfaces_the_message_not_bare_no_results() {
    // The exact 200 body the program got on 2026-12-21 (scratch/web/exa-rate-limited.txt).
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let body = std::fs::read_to_string(root.join("scratch/web/exa-rate-limited.txt"))
        .expect("fixture scratch/web/exa-rate-limited.txt — re-run the program once and copy the Exa dump");
    let err = parse_exa(&body).expect_err("rate-limit notice must be an error");
    assert!(!err.contains('\n'), "error must be one line: {err}");
    // the first 120 characters of the notice text, on one line
    assert!(
        err.contains("You've hit Exa's free MCP rate limit. Create a free Exa account to get your own usage allowance and rate limits. No paym"),
        "error must contain the first 120 chars of the notice: {err}"
    );
    assert!(!err.contains("returned no results"), "a non-empty answer must not claim a bare 'no results': {err}");
}

#[test]
fn mcp_text_without_parseable_result_is_an_error_with_the_text() {
    // 200 + one text block that yields no results (e.g. a rate-limit notice).
    let notice = "You've hit the free MCP rate limit. Create a free account to get your own usage allowance and rate limits. No payment method required.";
    for (name, parser) in [
        ("keenable", parse_keenable as fn(&str) -> Result<Vec<WebResult>, String>),
        ("exa", parse_exa as fn(&str) -> Result<Vec<WebResult>, String>),
        ("parallel", parse_parallel as fn(&str) -> Result<Vec<WebResult>, String>),
    ] {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","result":{{"content":[{{"type":"text","text":"{notice}"}}],"isError":true}}}}"#
        );
        let err = parser(&body).expect_err(&format!("{name} must reject a non-result text"));
        assert!(!err.contains('\n'), "{name}: error must be one line: {err}");
        assert!(
            err.contains("You've hit the free MCP rate limit"),
            "{name}: error must contain the first 120 chars of the text: {err}"
        );
        assert!(!err.contains("returned no results"), "{name}: must not be a bare 'no results': {err}");
    }
}

#[test]
fn raw_non_json_body_is_an_error_with_the_body_text() {
    // 200 with text that is neither JSON nor SSE — the engine answered, we cannot use it.
    let body = "<html><body>Request could not be completed. Please try again later.</body></html>";
    for (name, parser) in [
        ("keenable", parse_keenable as fn(&str) -> Result<Vec<WebResult>, String>),
        ("exa", parse_exa as fn(&str) -> Result<Vec<WebResult>, String>),
        ("parallel", parse_parallel as fn(&str) -> Result<Vec<WebResult>, String>),
    ] {
        let err = parser(body).expect_err(&format!("{name} must reject a non-JSON body"));
        assert!(!err.contains('\n'), "{name}: error must be one line: {err}");
        assert!(
            err.contains("Request could not be completed"),
            "{name}: error must contain the first 120 chars of the body: {err}"
        );
    }
}

#[test]
fn really_empty_answer_keeps_returned_no_results() {
    // An MCP envelope with no text content is a really empty answer: the bare message stays.
    let empty_text = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","result":{"content":[{"type":"text","text":"  "}]}}"#;
    for (name, parser) in [
        ("keenable", parse_keenable as fn(&str) -> Result<Vec<WebResult>, String>),
        ("exa", parse_exa as fn(&str) -> Result<Vec<WebResult>, String>),
        ("parallel", parse_parallel as fn(&str) -> Result<Vec<WebResult>, String>),
    ] {
        let err = parser(empty_text).expect_err(&format!("{name} must reject an empty text"));
        assert!(err.contains("no results"), "{name}: really empty answer keeps 'no results': {err}");
    }
}

// ---------------------------------------------------------------------------
// Small embedded copies of the W2 fixtures that mention "blocked"/"unavailable":
// a result that contains one of those words is a normal answer, not a block.
// ---------------------------------------------------------------------------

/// keenable 02.txt (small version, first result of query 02)
#[test]
fn keenable_result_mentioning_blocked_is_not_a_block() {
    let text = "Title: Anthropic Rattle: What a Verified Rust-Like Language Proves\nURL: https://spinny.dev/en/blog/anthropic-rattle-verified-rust-language\nID: srh_x.1\nSnippets:\nAn automated \"Claude Approvals\" bot answered within seconds that it was blocked because the pull request shows 2,000 or more changed files, more than the bot could read.\n";
    let body = serde_json::json!({"result":{"content":[{"type":"text","text":text}]}}).to_string();
    let items = parse_keenable(&body).expect("keenable result with 'blocked' must parse");
    assert!(!items.is_empty());
    assert!(items[0].url.contains("spinny.dev"), "url: {}", items[0].url);
}

/// keenable 19.txt (small version, first result of query 19)
#[test]
fn keenable_result_mentioning_unavailable_is_not_a_block() {
    let text = "Title: docs/content/actions/reference/workflows-and-actions/contexts.md at main · github/docs\nURL: https://github.com/github/docs/blob/main/content/actions/reference/workflows-and-actions/contexts.md\nID: srh_x.1\nSnippets:\n- **Contexts:** You can use most contexts at any point in your workflow, including when *default variables* would be unavailable. For example, you can use contexts with expressions to perform initial processing before the job is routed to a runner for execution.\n";
    let body = serde_json::json!({"result":{"content":[{"type":"text","text":text}]}}).to_string();
    let items = parse_keenable(&body).expect("keenable result with 'unavailable' must parse");
    assert!(!items.is_empty());
    assert!(items[0].url.contains("github.com"), "url: {}", items[0].url);
}

/// keenable 20.txt (small version, first result of query 20)
#[test]
fn keenable_result_mentioning_unavailable_still_parses_second() {
    let text = "Title: raw.githubusercontent.com/github/docs/main/content/actions/reference/workflows-and-actions/contexts.md\nURL: https://raw.githubusercontent.com/github/docs/main/content/actions/reference/workflows-and-actions/contexts.md\nID: srh_x.1\nSnippets:\n* **Contexts:** You can use most contexts at any point in your workflow, including when _default variables_ would be unavailable. For example, you can use contexts with expressions to perform initial processing before the job is routed to a runner for execution.\n";
    let body = serde_json::json!({"result":{"content":[{"type":"text","text":text}]}}).to_string();
    let items = parse_keenable(&body).expect("keenable result with 'unavailable' must parse");
    assert!(!items.is_empty());
    assert!(items[0].url.contains("raw.githubusercontent.com"), "url: {}", items[0].url);
}

/// exa 19.txt (small version, first result of query 19, SSE shape)
#[test]
fn exa_result_mentioning_unavailable_is_not_a_block() {
    let text = "Title: Contexts reference - GitHub Docs\nURL: https://docs.github.com/en/actions/reference/workflows-and-actions/contexts\nPublished: N/A\nAuthor: N/A\nHighlights:\n* **Contexts:** You can use most contexts at any point in your workflow, including when *default variables* would be unavailable. For example, you can use contexts with expressions to perform initial processing before the job is routed to a runner for execution.\n";
    let body = format!(
        "event: message\ndata: {}",
        serde_json::json!({"result":{"content":[{"type":"text","text":text}]}}).to_string()
    );
    let items = parse_exa(&body).expect("exa result with 'unavailable' must parse");
    assert!(!items.is_empty());
    assert!(items[0].url.contains("docs.github.com"), "url: {}", items[0].url);
}

/// exa 20.txt (small version, first result of query 20, SSE shape)
#[test]
fn exa_result_mentioning_unavailable_still_parses_second() {
    let text = "Title: Contexts reference - GitHub Docs\nURL: https://docs.github.com/en/actions/reference/workflows-and-actions/contexts\nPublished: N/A\nAuthor: N/A\nHighlights:\n* **Contexts:** You can use most contexts at any point in your workflow, including when *default variables* would be unavailable. For example, you can use contexts with expressions to perform initial processing before the job is routed to a runner for execution.\n";
    let body = format!(
        "event: message\ndata: {}",
        serde_json::json!({"result":{"content":[{"type":"text","text":text}]}}).to_string()
    );
    let items = parse_exa(&body).expect("exa result with 'unavailable' must parse");
    assert!(!items.is_empty());
    assert!(items[0].url.contains("docs.github.com"), "url: {}", items[0].url);
}

/// parallel 03.txt (small version, first result of query 03; "blocked"/"BlockEdge" in the URL and title)
#[test]
fn parallel_result_mentioning_blocked_is_not_a_block() {
    let payload = serde_json::json!({"results":[{"url":"https://blockedge.org/2026/12/21/anthropic-releases-rattle-a-rust-like-language-that-aims-to-verify-the-compiled-binary/","title":"Anthropic releases Rattle, a Rust-like language that aims to verify the compiled binary - BlockEdge","publish_date":"2026-12-21","excerpts":["Product Dec 21, 2026, 05:23 UTC\n\nAnthropic has released Rattle, an open-source programming language that lets developers prove their code correct down to the bytes a processor runs."]}]}).to_string();
    let body = serde_json::json!({"jsonrpc":"2.0","id":1234,"result":{"content":[{"type":"text","text":payload}],"isError":false}}).to_string();
    let items = parse_parallel(&body).expect("parallel result with 'blocked'/'BlockEdge' must parse");
    assert!(!items.is_empty());
    assert!(items[0].url.contains("blockedge.org"), "url: {}", items[0].url);
}

/// parallel 19.txt (small version, first result of query 19)
#[test]
fn parallel_result_mentioning_unavailable_is_not_a_block() {
    let payload = serde_json::json!({"results":[{"url":"https://docs.github.com/en/actions/reference/workflows-and-actions/contexts","title":"Contexts reference","publish_date":null,"excerpts":["* **Contexts:** You can use most contexts at any point in your workflow, including when *default variables* would be unavailable. For example, you can use contexts with expressions to perform initial processing before the job is routed to a runner for execution."]}]}).to_string();
    let body = serde_json::json!({"jsonrpc":"2.0","id":1234,"result":{"content":[{"type":"text","text":payload}],"isError":false}}).to_string();
    let items = parse_parallel(&body).expect("parallel result with 'unavailable' must parse");
    assert!(!items.is_empty());
    assert!(items[0].url.contains("docs.github.com"), "url: {}", items[0].url);
}

/// parallel 20.txt (small version, first result of query 20)
#[test]
fn parallel_result_mentioning_unavailable_still_parses_second() {
    let payload = serde_json::json!({"results":[{"url":"https://docs.github.com/en/actions/reference/workflows-and-actions/contexts","title":"Contexts reference","publish_date":null,"excerpts":["* **Contexts:** You can use most contexts at any point in your workflow, including when *default variables* would be unavailable. For example, you can use contexts with expressions to perform initial processing before the job is routed to a runner for execution."]}]}).to_string();
    let body = serde_json::json!({"jsonrpc":"2.0","id":1234,"result":{"content":[{"type":"text","text":payload}],"isError":false}}).to_string();
    let items = parse_parallel(&body).expect("parallel result with 'unavailable' must parse");
    assert!(!items.is_empty());
    assert!(items[0].url.contains("docs.github.com"), "url: {}", items[0].url);
}
