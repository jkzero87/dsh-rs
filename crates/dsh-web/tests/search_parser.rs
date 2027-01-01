//! Unit tests of the W2 search parsers, fully offline, on small answers in the format of each
//! engine, with invented text (tests/fixtures/search/).

use std::path::PathBuf;

use dsh_web::search::{
    merge_results, normalize_url, parse_bing_rss, parse_csdn, parse_exa, parse_juejin,
    parse_keenable, parse_parallel, text_contains_term, WebResult,
};

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/search").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn bing_rss_parses_title_url_snippet() {
    let items = parse_bing_rss(&fixture("bing.xml")).expect("bing-rss must parse");
    let titles: Vec<_> = items.iter().map(|it| it.title.as_deref()).collect();
    // the entities of a title, a URL and a snippet are decoded
    assert_eq!(titles, [Some("First invented page"), Some("Salt & Pepper - Example"), Some("Third page")]);
    let urls: Vec<_> = items.iter().map(|it| it.url.as_str()).collect();
    assert_eq!(urls, ["https://example.com/first/?a=1&b=2", "https://example.org/salt", "https://example.net/third"]);
    assert_eq!(items[1].snippet.as_deref(), Some("A \"quoted\" word."));
}

/// The two invented results that exa.txt, keenable.json and parallel.json carry.
fn assert_two_results(engine: &str, items: &[WebResult]) {
    let got: Vec<_> = items.iter().map(|it| (it.title.as_deref(), it.url.as_str())).collect();
    assert_eq!(
        got,
        [
            (Some("First invented page"), "https://example.com/first"),
            (Some("Second invented page"), "https://example.org/second"),
        ],
        "{engine}"
    );
    assert!(items[0].snippet.as_deref().unwrap_or("").contains("Text of the first page."), "{engine}: {:?}", items[0].snippet);
}

#[test]
fn exa_parses_title_url_snippet_from_sse() {
    assert_two_results("exa", &parse_exa(&fixture("exa.txt")).expect("exa SSE must parse"));
}

#[test]
fn keenable_parses_title_url_snippet() {
    assert_two_results("keenable", &parse_keenable(&fixture("keenable.json")).expect("keenable MCP must parse"));
}

#[test]
fn parallel_parses_title_url_snippet() {
    assert_two_results("parallel", &parse_parallel(&fixture("parallel.json")).expect("parallel MCP must parse"));
}

#[test]
fn csdn_parses_title_url_snippet() {
    let items = parse_csdn(&fixture("csdn.json")).expect("csdn must parse");
    assert_eq!(items.len(), 1);
    // the <em> highlight marks are dropped from the title and the snippet
    assert_eq!(items[0].title.as_deref(), Some("Rust智能体上下文压缩实现"));
    assert_eq!(items[0].url, "https://blog.csdn.net/example/article/details/123456");
    assert_eq!(items[0].snippet.as_deref(), Some("一个Rust上下文压缩引擎的实现。"));
}

#[test]
fn juejin_parses_title_url_snippet() {
    let items = parse_juejin(&fixture("juejin.json")).expect("juejin must parse");
    assert_eq!(items.len(), 1);
    // the <em> highlight marks are dropped, the URL is built from the article id
    assert_eq!(items[0].title.as_deref(), Some("Rust智能体框架"));
    assert_eq!(items[0].url, "https://juejin.cn/post/7000000000000000001");
    assert_eq!(items[0].snippet.as_deref(), Some("上下文压缩的Rust实现"));
}

#[test]
fn blocked_page_is_an_error_not_zero_results() {
    let captcha = fixture("blocked.html");
    for (name, parser) in [
        ("bing-rss", parse_bing_rss as fn(&str) -> Result<Vec<WebResult>, String>),
        ("exa", parse_exa as fn(&str) -> Result<Vec<WebResult>, String>),
        ("keenable", parse_keenable as fn(&str) -> Result<Vec<WebResult>, String>),
        ("parallel", parse_parallel as fn(&str) -> Result<Vec<WebResult>, String>),
        ("csdn", parse_csdn as fn(&str) -> Result<Vec<WebResult>, String>),
        ("juejin", parse_juejin as fn(&str) -> Result<Vec<WebResult>, String>),
    ] {
        let err = parser(&captcha).expect_err(&format!("{name} must reject the captcha page"));
        assert!(err.to_lowercase().contains("blocked") || err.to_lowercase().contains("unrecognized") || err.to_lowercase().contains("not"),
            "{name} gave a clear error: {err}");
    }
}

#[test]
fn empty_bing_channel_is_an_error_not_zero_results() {
    let body = fixture("bing-empty.xml"); // empty <channel>, zero <item>
    let err = parse_bing_rss(&body).expect_err("empty Bing channel must be an error");
    assert!(err.to_lowercase().contains("no results"), "error: {err}");
}

#[test]
fn blocked_and_empty_mcp_bodies_are_errors() {
    assert!(parse_exa("<html>not a result</html>").is_err());
    assert!(parse_keenable("<html>not a result</html>").is_err());
    assert!(parse_parallel("<html>not a result</html>").is_err());
    assert!(parse_csdn("<html>not a result</html>").is_err());
    assert!(parse_juejin("<html>not a result</html>").is_err());
    assert!(parse_exa("").is_err());
    assert!(parse_keenable("").is_err());
    assert!(parse_parallel("").is_err());
    assert!(parse_csdn("").is_err());
    assert!(parse_juejin("").is_err());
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

#[test]
fn term_match_accepts_digits_after_a_term_and_treats_underscore_as_separator() {
    // digits may follow: versioned model names and GPU codes match
    assert!(text_contains_term("Qwen3.5 部署实战", "Qwen"));
    assert!(text_contains_term("Qwen4-35B 调优实录", "Qwen"));
    assert!(text_contains_term("RTX50系驱动安装", "RTX"));
    assert!(text_contains_term("rtx4090 性能实测", "RTX"));
    // letters may not follow: no mid-word matches
    assert!(!text_contains_term("google 搜索", "go"));
    assert!(!text_contains_term("rustic 风格", "rust"));
    // an underscore separates words
    assert!(text_contains_term("modelcontextprotocol_rust-AI人工智能资源", "rust"));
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
    // The format of a 200 answer that carries only a notice.
    let body = fixture("exa-rate-limited.txt");
    let err = parse_exa(&body).expect_err("rate-limit notice must be an error");
    assert!(!err.contains('\n'), "error must be one line: {err}");
    // the notice text, on one line, cut at 120 characters
    assert!(
        err.contains("Invented notice: the free limit of this search is used up. Fix: wait a while, or make an account to get a limit of your"),
        "error must carry the start of the notice: {err}"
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
        serde_json::json!({"result":{"content":[{"type":"text","text":text}]}})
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
        serde_json::json!({"result":{"content":[{"type":"text","text":text}]}})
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
