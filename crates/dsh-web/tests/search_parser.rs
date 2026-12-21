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
