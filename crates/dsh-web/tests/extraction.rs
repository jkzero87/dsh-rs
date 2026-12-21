//! Unit tests of the extraction pipeline with small inline HTML: entities, nested dropped tags,
//! unclosed tags, list pages, junk sections, JSON bodies, plain-text bodies, plus the focus
//! mechanics (budget, gaps, fallback) and the UTF-16 primitives.

use dsh_web::{
    BlockKind, Options, Section, clean_blocks, focus_text, is_json_body, is_junk_section,
    list_level, process_body, sections_of, sections_of_body, utf16_len, utf16_slice, js_trim,
};

fn texts(blocks: &[dsh_web::Block<'_>]) -> Vec<String> {
    blocks.iter().map(|b| b.text.to_string()).collect()
}

// ---------------------------------------------------------------------------
// Entities
// ---------------------------------------------------------------------------

#[test]
fn entities_named_numeric_and_unknown() {
    let html = "<p>caf&eacute; &amp; &#241; &#x41; &foo; &#x110000; &nbsp;x</p>";
    let blocks = clean_blocks(html);
    assert_eq!(blocks.len(), 1);
    // named (é), amp, numeric decimal (ñ), numeric hex (A), unknown named kept as written,
    // out-of-range numeric kept as written, &nbsp; becomes a space (collapsed).
    assert_eq!(blocks[0].text, "café & ñ A &foo; &#x110000; x");
}

#[test]
fn entity_text_is_copied_but_clean_text_is_borrowed() {
    let html = "<p>hello world</p>";
    let blocks = clean_blocks(html);
    assert!(
        matches!(blocks[0].text, std::borrow::Cow::Borrowed(_)),
        "clean text should borrow from the page"
    );
    let html = "<p>a &amp; b</p>";
    let blocks = clean_blocks(html);
    assert!(
        matches!(blocks[0].text, std::borrow::Cow::Owned(_)),
        "entities force a copy"
    );
    assert_eq!(blocks[0].text, "a & b");
}

// ---------------------------------------------------------------------------
// Nested dropped tags, drop hints, raw text
// ---------------------------------------------------------------------------

#[test]
fn nested_dropped_tags_and_drop_hints() {
    let html = "<nav><div class=\"menu\">skip</div>nav</nav><aside>skip</aside>\
<div class=\"sidebar\">skip</div><p>keep &lt;me&gt;</p>";
    let blocks = clean_blocks(html);
    assert_eq!(texts(&blocks), vec!["keep <me>"]);
}

#[test]
fn raw_text_tags_skip_their_content() {
    let html = "<div><script>var a = \"<p>\"; if (1 < 2) {}</script>\
<style>p > span { color: red }</style><p>after</p></div>";
    let blocks = clean_blocks(html);
    assert_eq!(texts(&blocks), vec!["after"]);

    // unclosed raw text: everything to the end of the document is skipped
    let html = "<p>before</p><script>never closed <p>x</p>";
    let blocks = clean_blocks(html);
    assert_eq!(texts(&blocks), vec!["before"]);
}

#[test]
fn nested_same_tag_and_stray_closings() {
    let html = "<div><div>inner</div>outer</div>";
    assert_eq!(texts(&clean_blocks(html)), vec!["inner", "outer"]);

    let html = "<p>a</span></p>b";
    assert_eq!(texts(&clean_blocks(html)), vec!["a", "b"]);
}

// ---------------------------------------------------------------------------
// Unclosed tags
// ---------------------------------------------------------------------------

#[test]
fn unclosed_tags_flush_at_end() {
    let html = "<p>one<p>two<div><span>three";
    let blocks = clean_blocks(html);
    assert_eq!(texts(&blocks), vec!["one", "two", "three"]);
}

#[test]
fn duplicate_paragraphs_deduped_headings_kept() {
    let html = "<p>dup</p><p>dup</p><h2>dup</h2>";
    let blocks = clean_blocks(html);
    let kinds: Vec<(BlockKind, String)> =
        blocks.iter().map(|b| (b.kind, b.text.to_string())).collect();
    assert_eq!(
        kinds,
        vec![(BlockKind::P, "dup".into()), (BlockKind::H, "dup".into())]
    );
}

// ---------------------------------------------------------------------------
// Containers
// ---------------------------------------------------------------------------

#[test]
fn container_filter_keeps_the_best_region() {
    let html = "<main><p>principal content here</p><p>more principal</p></main>\
<div><p>side</p></div>";
    let blocks = clean_blocks(html);
    assert_eq!(
        texts(&blocks),
        vec!["principal content here", "more principal"],
        "the best container wins; blocks outside every container are dropped"
    );
}

// ---------------------------------------------------------------------------
// List pages
// ---------------------------------------------------------------------------

#[test]
fn list_page_promotes_items_and_uses_skim_mode() {
    let html = "<h1>Top 10 bandas de la década</h1>\
<p>1. Gaira (1990)</p>\
<p>2. Herencia de Santos (1991)</p>\
<p>3. Maloka (1992)</p>\
<p>4. Café (1993)</p>\
<p>5. Kraken (1994)</p>\
<p>6. Zappers (1995)</p>";
    let sections = sections_of(clean_blocks(html));
    // 6 item paragraphs promoted to level-9 headings + the title section
    assert_eq!(sections.len(), 7);
    assert!(list_level(&sections, "bandas").is_some());

    let focused = focus_text(&sections, "top 10 bandas", &Options::default());
    assert_eq!(focused.mode, dsh_web::Mode::Skim);
    assert!(focused.text.contains("## 1. Gaira (1990)"));
    assert_eq!(focused.total, 7);
    // the title section is skipped by the skim views, but the BM25 pass adds it back with its
    // full render inside the leftover skim budget, so nothing is omitted (verified against the
    // oracle module with node: {"mode":"skim","omitted":0,"total":7}).
    assert_eq!(focused.omitted, 0);
}

#[test]
fn non_list_page_uses_bm25_focus() {
    let html = "<h1>Introducción</h1>\
<p>El ownership evita el uso después del movimiento.</p>\
<h2>Movimientos</h2>\
<p>Cuando sale el scope el valor se mueve.</p>";
    let sections = sections_of(clean_blocks(html));
    assert!(list_level(&sections, "ownership").is_none());

    let focused = focus_text(&sections, "ownership", &Options::default());
    assert_eq!(focused.mode, dsh_web::Mode::Focus);
    assert!(focused.text.contains("## Introducción"));
    assert!(focused.text.contains("ownership"));
}

// ---------------------------------------------------------------------------
// Junk sections
// ---------------------------------------------------------------------------

#[test]
fn junk_sections_detection() {
    let s = Section { heading: "MÁS SOBRE: rock".into(), level: 2, body: String::new() };
    assert!(is_junk_section(&s), "junk heading");

    let s = Section { heading: "Compartir".into(), level: 3, body: String::new() };
    assert!(is_junk_section(&s), "junk heading");

    let s = Section { heading: "Temas".into(), level: 2, body: "a • b • c • d • e".into() };
    assert!(is_junk_section(&s), "four separators");

    let s = Section {
        heading: "Generos".into(),
        level: 2,
        body: "rock, pop, jazz, blues, folk, metal".into(),
    };
    assert!(is_junk_section(&s), "six short comma items");

    let s = Section {
        heading: "Historia".into(),
        level: 2,
        body: "La banda se formó en 1990. En 1992 lanzaron su debut.".into(),
    };
    assert!(!is_junk_section(&s), "two sentence ends is prose");
}

#[test]
fn all_junk_page_keeps_all_sections() {
    let sections = vec![
        Section { heading: "Compartir".into(), level: 3, body: String::new() },
        Section { heading: "Etiquetas".into(), level: 3, body: String::new() },
    ];
    let f = focus_text(&sections, "", &Options::default());
    assert_eq!(f.mode, dsh_web::Mode::Fallback);
    assert!(f.text.contains("Compartir"));
    assert!(f.text.contains("Etiquetas"));
    assert_eq!(f.omitted, 0);
    assert_eq!(f.total, 2);
}

// ---------------------------------------------------------------------------
// JSON bodies
// ---------------------------------------------------------------------------

#[test]
fn json_body_goes_raw() {
    assert!(is_json_body("  {\"a\": 1}  "));
    assert!(is_json_body("[1, 2, 3]"));
    assert!(!is_json_body("{bad}"));
    assert!(!is_json_body("text {x}"));
    assert!(!is_json_body(""));

    let content = "{\n  \"name\": \"gpui\",\n  \"nested\": {\"a\": [1, 2]}\n}";
    let f = process_body("text", content, Some("name"));
    assert_eq!(f.mode, dsh_web::Mode::Raw);
    assert_eq!(f.text, content);
    assert_eq!(f.omitted, 0);
    assert_eq!(f.total, 1);
}

// ---------------------------------------------------------------------------
// Plain-text bodies
// ---------------------------------------------------------------------------

#[test]
fn plain_text_body_splits_paragraphs() {
    let content = "Primer párrafo.\n\nSegundo párrafo.\n\n\nTercero.";
    let sections = sections_of_body("text", content);
    assert_eq!(sections.len(), 3);
    assert_eq!(sections[0].body, "Primer párrafo.");
    assert_eq!(sections[1].body, "Segundo párrafo.");
    assert_eq!(sections[2].body, "Tercero.");
    assert!(sections.iter().all(|s| s.heading.is_empty() && s.level == 0));

    // html kind goes through clean_blocks
    let sections = sections_of_body("html", "<h1>T</h1><p>cuerpo</p>");
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].heading, "T");
    assert_eq!(sections[0].body, "cuerpo");
}

// ---------------------------------------------------------------------------
// Focus mechanics: budget, gaps, fallback
// ---------------------------------------------------------------------------

#[test]
fn focus_budget_cut_and_gap_markers() {
    let big = "palabra ".repeat(1000); // 8000 chars ≈ 2287 tokens > 1200 budget
    let sections = vec![
        Section { heading: "Uno".into(), level: 2, body: big.clone() },
        Section { heading: "Dos".into(), level: 2, body: big.clone() },
        Section { heading: "Tres".into(), level: 2, body: big },
    ];
    let f = focus_text(&sections, "palabra", &Options::default());
    assert_eq!(f.mode, dsh_web::Mode::Focus);
    assert!(f.text.starts_with("## Uno"), "the first matched section is always added");
    assert!(!f.text.contains("## Dos"));
    // the budget cut (floor(1200 * 3.5) = 4200 UTF-16 units) slices the text while the first
    // section is still open, so the gap marker that follows it never appears (verified against
    // the oracle module with node: gap=false, cut=true, text length 4238).
    assert!(!f.text.contains("[... 2 secciones omitidas]"));
    assert!(f.text.contains("[... sección cortada por presupuesto]"));
    assert_eq!(f.omitted, 2);
    assert_eq!(f.total, 3);
}

#[test]
fn fallback_without_query_cuts_at_fallback_budget() {
    let body = "cuerpo".repeat(2000); // 12000 chars
    let sections: Vec<Section> = (0..5)
        .map(|i| Section { heading: format!("S{i}"), level: 2, body: body.clone() })
        .collect();
    let f = focus_text(&sections, "", &Options::default());
    assert_eq!(f.mode, dsh_web::Mode::Fallback);
    assert!(f.text.contains("[... texto cortado en 3000 tokens]"));
    assert_eq!(f.omitted, 0);
    assert_eq!(f.total, 5);
}

// ---------------------------------------------------------------------------
// UTF-16 primitives and trim
// ---------------------------------------------------------------------------

#[test]
fn utf16_primitives() {
    assert_eq!(utf16_len("a😀b"), 4);
    assert_eq!(utf16_slice("a😀b", 0, 3), "a😀");
    assert_eq!(utf16_slice("a😀b", 1, 3), "😀");
    assert_eq!(utf16_slice("a😀b", 3, 4), "b");
    assert_eq!(utf16_slice("abc", 1, 2), "b");
    // a boundary inside a surrogate pair rounds down to the pair start
    assert_eq!(utf16_slice("a😀b", 0, 2), "a");

    assert_eq!(js_trim(" \u{FEFF}hola\u{A0} "), "hola");
}

// ---------------------------------------------------------------------------
// clean_blocks byte positions with letters that change length in lower case
// ---------------------------------------------------------------------------

/// İ (U+0130), ẞ (U+1E9E) and K (U+212A) all change byte length when lowered, so a
/// lowercased copy of the page is longer or shorter than the original and byte positions from
/// the copy must not be applied to the page.
#[test]
fn raw_text_after_length_changing_lowercase_letters() {
    for letter in ['İ', 'ẞ', 'K'] {
        for n in 1..=4 {
            let html = format!("{letter}{}<script>SECRET-SCRIPT-{letter}</script><p>after ñ</p>", letter.to_string().repeat(n - 1));
            let blocks = clean_blocks(&html);
            let text = blocks.iter().map(|b| b.text.to_string()).collect::<Vec<_>>().join(" ");
            assert!(text.contains("after ñ"), "letter {letter:?} n={n}: missing 'after ñ' in {text:?}");
            assert!(!text.contains("SECRET-SCRIPT"), "letter {letter:?} n={n}: script text leaked in {text:?}");
        }
    }
}
