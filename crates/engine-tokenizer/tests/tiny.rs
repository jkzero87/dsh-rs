//! Test (a) of piece E2: the rules of the tokenizer, on a tiny vocabulary this test writes itself.
//!
//! The expected ids are the oracle's: tools/token_oracle.py encode on the very same vocabulary, run
//! through scratch/e2/gen_tiny.py, which also prints the file contents embedded below. If this test ever
//! fails, the cause is in the crate, never in these numbers.
//!
//! The vocabulary (27 tokens, ids 0..=26):
//!   0..=14  one-letter tokens a b c d e h i n l o r t < | >
//!   15 "Ġ"   the byte alphabet's spelling of one space byte      16 "Ġa"  space + a
//!   17 "ab"  18 "ba"  19 "aa"   merge results of "b a", "a b", "a a"
//!   20 "hello"        no merge reaches it: only a whole-piece lookup finds it
//!   21 "<|end|>" type 4,  22 "<|end|>of|>" type 3 (21 is its prefix: longest literal must win)
//!   23 "<|你好|>" type 3   a character off the byte alphabet: its text is the literal UTF-8
//!   24 "<|\u{10000}|>" type 4   non-BMP: a surrogate pair in vocab.json
//!   25 "zz" type 3     a piece that IS a special token        26 "z"
//!
//! The directory goes under scratch/e2/ in the workspace, as the task asks for temp files.

use engine_tokenizer::Tokenizer;

const VOCAB: &str = r#"{"a": 0, "b": 1, "c": 2, "d": 3, "e": 4, "h": 5, "i": 6, "n": 7, "l": 8, "o": 9, "r": 10, "t": 11, "<": 12, "|": 13, ">": 14, "\u0120": 15, "\u0120a": 16, "ab": 17, "ba": 18, "aa": 19, "hello": 20, "<|end|>": 21, "<|end|>of|>": 22, "<|\u4f60\u597d|>": 23, "<|\ud800\udc00|>": 24, "zz": 25, "z": 26}
"#;
const MERGES: &str = "b a\na b\na a";
const TYPES: &str = "[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 3, 3, 4, 3, 0]\n";
const TJSON: &str = "{\"pre\": \"qwen4\"}\n";

/// Write the tiny vocabulary into scratch/e2/<name> under the workspace and return its path.
fn tiny_dir(name: &str) -> std::path::PathBuf {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = root.join("../../scratch/e2/tiny-rust-").join(name);
    std::fs::create_dir_all(&dir).expect("create the tiny vocabulary directory");
    std::fs::write(dir.join("vocab.json"), VOCAB).expect("write vocab.json");
    std::fs::write(dir.join("merges.txt"), MERGES).expect("write merges.txt");
    std::fs::write(dir.join("token_type.json"), TYPES).expect("write token_type.json");
    std::fs::write(dir.join("tokenizer.json"), TJSON).expect("write tokenizer.json");
    dir
}

fn load(name: &str) -> Tokenizer {
    Tokenizer::load(tiny_dir(name)).unwrap_or_else(|e| panic!("tiny vocabulary {name}: {e}"))
}

/// A piece that is a vocabulary entry is that token at once, without merging: no merge reaches "hello".
#[test]
fn whole_piece_is_that_token() {
    let mut tok = load("whole");
    assert_eq!(tok.encode(vec![("hello", false)].into_iter()), vec![20]);
}

/// Merges run lowest rank first, not leftmost first: in "aba" the pair (b,a) at rank 0 beats (a,b) at rank 1.
#[test]
fn rank_beats_position() {
    let mut tok = load("rank");
    assert_eq!(tok.encode(vec![("aba", false)].into_iter()), vec![0, 18]);
}

/// On equal ranks the leftmost pair wins: "aaaa" merges at 0, then at 1, leaving two "aa".
#[test]
fn leftmost_tie() {
    let mut tok = load("tie");
    assert_eq!(tok.encode(vec![("aaaa", false)].into_iter()), vec![19, 19]);
}

/// In a special segment the longest literal wins: "<|end|>of|>" over its own prefix "<|end|>".
#[test]
fn longest_literal() {
    let mut tok = load("longest");
    assert_eq!(tok.encode(vec![("<|end|>of|>", true)].into_iter()), vec![22]);
    let mut tok = load("alone");
    assert_eq!(tok.encode(vec![("<|end|>", true)].into_iter()), vec![21]);
}

/// Literals become their id and the text between them is tokenized normally.
#[test]
fn literals_and_text_between() {
    let mut tok = load("between");
    // "hi " -> h i Ġ; the literal; " there" -> Ġ t h e r e
    assert_eq!(
        tok.encode(vec![("hi <|end|> there", true)].into_iter()),
        vec![5, 6, 15, 21, 15, 11, 5, 4, 10, 4]
    );
    // "<|end|>abc<|end|>of|>": literal, then "abc" BPE-d (a b -> ab at rank 1), then the longer literal.
    assert_eq!(
        tok.encode(vec![("<|end|>abc<|end|>of|>", true)].into_iter()),
        vec![21, 17, 2, 22]
    );
}

/// In a data segment no literal is ever recognized: "<|end|>" is plain text, piece by piece.
#[test]
fn literal_in_data_is_plain_text() {
    let mut tok = load("data");
    // "<|" "end" "|>" -> < | e n d | >
    assert_eq!(
        tok.encode(vec![("<|end|>", false)].into_iter()),
        vec![12, 13, 4, 7, 3, 13, 14]
    );
}

/// A piece that is a vocabulary entry is that token at once, unless the entry is a special token:
/// "zz" is type 3, so in data it is BPE-d from its single bytes, while in a special segment it is the literal.
#[test]
fn special_piece_is_not_whole() {
    let mut tok = load("special-piece");
    assert_eq!(tok.encode(vec![("zz", false)].into_iter()), vec![26, 26]);
    assert_eq!(tok.encode(vec![("zz", true)].into_iter()), vec![25]);
}

/// A 5000-character piece: above 64 symbols the heap merge runs, and gives the same ids as the scan would.
#[test]
fn long_piece_uses_the_heap() {
    let mut tok = load("heap");
    let text = "a".repeat(5000);
    let ids = tok.encode(vec![(text.as_str(), false)].into_iter());
    assert_eq!(ids, vec![19; 2500]);
}

/// vocab.json spells bytes in the GPT-2 byte alphabet: " a" is the entry "Ġa", one token.
#[test]
fn byte_alphabet_spelling() {
    let mut tok = load("alphabet");
    assert_eq!(tok.encode(vec![(" a", false)].into_iter()), vec![16]);
}

/// Every segment is tokenized on its own: the split never crosses a segment boundary.
#[test]
fn segments_are_tokenized_apart() {
    let mut tok = load("segments");
    assert_eq!(tok.encode(vec![("a", false), ("b", false)].into_iter()), vec![0, 1]);
    // "ab" is a whole token in one segment; in the next segment "cd" starts afresh.
    assert_eq!(
        tok.encode(vec![("ab", false), ("cd", false)].into_iter()),
        vec![17, 2, 3]
    );
}

/// Non-BMP and off-alphabet special literals match, and their raw bytes are the literal UTF-8.
#[test]
fn special_texts() {
    let mut tok = load("specials");
    assert_eq!(tok.encode(vec![("<|\u{10000}|>", true)].into_iter()), vec![24]);
    assert_eq!(tok.encode(vec![("<|你好|>", true)].into_iter()), vec![23]);

    assert_eq!(tok.token_bytes(15), Some(" ".as_bytes())); // Ġ is the space byte
    assert_eq!(tok.token_bytes(16), Some(" a".as_bytes())); // Ġa is space + a
    assert_eq!(tok.token_bytes(20), Some(b"hello".as_slice()));
    assert_eq!(tok.token_bytes(23), Some("<|你好|>".as_bytes()));
    assert_eq!(tok.token_bytes(24), Some("<|\u{10000}|>".as_bytes()));
    assert_eq!(tok.token_bytes(25), Some(b"zz".as_slice()));
    assert_eq!(tok.token_bytes(27), None); // outside the vocabulary
    assert_eq!(tok.token_bytes(u32::MAX), None);
}

/// Pieces repeat: the memo gives the same ids as a cold run, and clear_memo drops it (the oracle's _piece_ids).
#[test]
fn memo_gives_the_same_ids() {
    let mut tok = load("memo");
    let long = "a".repeat(70);
    let segs = || vec![("hi <|end|> there", true), ("zz", false), (long.as_str(), false)];
    let first = tok.encode(segs().into_iter());
    assert_eq!(tok.encode(segs().into_iter()), first);
    assert_eq!(tok.encode(segs().into_iter()), first);
    tok.clear_memo();
    assert_eq!(tok.encode(segs().into_iter()), first);
    // The 70-byte piece is over the 64-byte memo bound, so it is never cached; the rest is, and both agree.
}

/// No segments: no ids.
#[test]
fn empty_input() {
    let mut tok = load("empty");
    assert_eq!(tok.encode(std::iter::empty()), Vec::<u32>::new());
}

/// The loader refuses any "pre" other than "qwen4".
#[test]
fn load_refuses_other_pre() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = root.join("../../scratch/e2/tiny-rust-pre");
    std::fs::create_dir_all(&dir).expect("create dir");
    std::fs::write(dir.join("vocab.json"), VOCAB).unwrap();
    std::fs::write(dir.join("merges.txt"), MERGES).unwrap();
    std::fs::write(dir.join("token_type.json"), TYPES).unwrap();
    std::fs::write(dir.join("tokenizer.json"), "{\"pre\": \"gemma4\"}\n").unwrap();
    let err = match Tokenizer::load(&dir) {
        Ok(_) => panic!("gemma4 must be refused"),
        Err(e) => e,
    };
    assert!(err.contains("qwen4"), "error mentions qwen4: {err}");
}