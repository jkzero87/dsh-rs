//! Qwen4's tokenizer in Rust: the same ids as Basalt 0.9.0's `tools/tokenizer.py` for the same segments.
//!
//! Rewritten after Basalt's tokenizer (MIT, Jesús Gulfo) and its hand-written qwen35 split in
//! `pretok_qwen35.cpp`, whose rules come from llama.cpp (MIT, Kabir Potdar). See NOTICE.
//!
//! The pieces, in the order the oracle runs them:
//! 1. Segments are concatenated; `special` segments allow token type 3/4 literals, `plain` (data) segments do not.
//! 2. Literals match leftmost-longest on the concatenated text (the oracle's longest-first regex alternation);
//!    a match starting inside a data span stays ordinary text but is still consumed.
//! 3. The text between matches is split at the segment boundaries (`cuts`) and each part is pre-tokenized on its
//!    own with the qwen35 split (`pretok`), so a split never crosses a segment boundary.
//! 4. Each piece is BPE-d: a piece that is a vocabulary entry is that token at once (unless the entry is a
//!    special token), otherwise merges run from single bytes, lowest rank first, leftmost on a tie; above 64
//!    symbols the heap version keeps it linearithmic. Pieces up to 64 bytes are memoized, at most 200000.

mod bytealpha;
mod classes;
mod littrie;
mod pretok;
mod spanmap;

use std::collections::HashMap;
use std::path::Path;

use spanmap::{PairMap, SpanMap};

/// A symbol that is not a token of the vocabulary: it can take part in no merge and ends as an error, like the
/// oracle's KeyError.
const FROZEN: u32 = u32::MAX;
/// A symbol merged away in the heap BPE (the oracle's `None`), kept out of the result.
const MERGED: u32 = u32::MAX - 1;
/// Pieces up to this many bytes are memoized (the task bounds the memo; ids do not depend on it).
const MEMO_BYTES: usize = 64;
/// The memo's entry cap, the oracle's PIECE_CACHE_MAX.
const MEMO_MAX: usize = 200_000;

/// A min-heap entry of the heap BPE: (rank, position, left, right), compared in that order like the oracle's
/// tuples. At most one entry per position can be fresh, so entries that tie on (rank, position) never change
/// the result.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct HeapEntry {
    rank: u32,
    pos: i64,
    left: u32,
    right: u32,
}

struct Scratch {
    text: String,
    spans: Vec<(usize, usize)>,
    cuts: Vec<usize>,
    pieces: Vec<(u32, u32)>,
    mapped: Vec<u8>,
    syms: Vec<u32>,
}

/// The tokenizer: vocabulary, merges, literals and the piece memo. Load one per model directory; `encode` takes
/// segments as (text, special) pairs and returns token ids.
pub struct Tokenizer {
    // Token spellings and raw bytes, one buffer each with per-id offsets (not one String per token).
    spell: Vec<u8>,
    raw: Vec<u8>,
    raw_off: Vec<(u32, u32)>,
    // Token types (0..=4); a missing entry reads as 0. Types 3 and 4 are the literals.
    types: Vec<u8>,
    by_spell: SpanMap,
    // Merge pair of token ids -> rank; rank -> the merged token's id (FROZEN when the merge leaves the vocabulary).
    ranks: PairMap,
    merge_target: Vec<u32>,
    // byte -> the token that spells that one byte alone (FROZEN when there is none).
    single: Vec<u32>,
    lit: littrie::LitTrie,
    // piece bytes -> ids; at most MEMO_MAX pieces, only pieces up to MEMO_BYTES bytes.
    memo: HashMap<Vec<u8>, Vec<u32>>,
    scratch: Scratch,
}

impl Tokenizer {
    /// Load vocab.json, merges.txt, token_type.json and tokenizer.json from `dir`. Refuses any "pre" other than
    /// "qwen4". Errors carry the same wording the oracle's loader uses where it has one.
    pub fn load(dir: impl AsRef<Path>) -> Result<Self, String> {
        let dir = dir.as_ref();
        let read = |name: &str| {
            std::fs::read_to_string(dir.join(name)).map_err(|e| format!("{}/{}: {}", dir.display(), name, e))
        };

        let tj: serde_json::Value =
            serde_json::from_str(&read("tokenizer.json")?).map_err(|e| format!("tokenizer.json: {e}"))?;
        let pre = tj
            .get("pre")
            .and_then(|v| v.as_str())
            .ok_or("tokenizer.json has no \"pre\"")?;
        if pre != "qwen4" {
            return Err(format!(
                "this crate loads only \"pre\": \"qwen4\", tokenizer.json says {pre:?}"
            ));
        }

        // vocab.json: a hand scan, the file is 5.7 MB of escaped strings and nothing else.
        let vtext = read("vocab.json")?;
        let (entries, n) = parse_vocab_json(&vtext)?;
        let mut spell: Vec<u8> = Vec::with_capacity(vtext.len() / 2);
        let mut spell_off_local: Vec<(u32, u32)> = vec![(0, 0); n];
        let mut seen = vec![false; n];
        let vb = vtext.as_bytes();
        for &(id, ks, ke) in &entries {
            if id as usize >= n {
                return Err(format!("vocab.json: id {id} is outside 0..{}", n.saturating_sub(1)));
            }
            if seen[id as usize] {
                return Err(format!("vocab.json: duplicate id {id}"));
            }
            seen[id as usize] = true;
            let off = spell.len() as u32;
            decode_json_string(vb, ks, ke, &mut spell)?;
            spell_off_local[id as usize] = (off, spell.len() as u32 - off);
        }
        if !seen.iter().all(|&s| s) {
            return Err("vocab.json: the ids are not dense".to_string());
        }
        let spell_off = spell_off_local;

        let tv: Vec<i64> = serde_json::from_str(&read("token_type.json")?)
            .map_err(|e| format!("token_type.json: {e}"))?;
        let mut types: Vec<u8> = Vec::with_capacity(tv.len());
        for &t in &tv {
            if !(0..=255).contains(&t) {
                return Err(format!("token_type.json: type {t} is outside 0..255"));
            }
            types.push(t as u8);
        }

        let mut by_spell = SpanMap::new(n);
        for (id, &(off, len)) in spell_off.iter().enumerate() {
            if !by_spell.insert(&spell, off, len, id as u32) {
                return Err(format!(
                    "vocabulary has duplicate tokens: {} entries, token {} repeats",
                    n, id
                ));
            }
        }

        let mut lit = littrie::LitTrie::new();
        for (id, &(off, len)) in spell_off.iter().enumerate() {
            if matches!(types.get(id), Some(3) | Some(4)) {
                if len == 0 {
                    return Err(format!("token {id} is an empty special"));
                }
                lit.insert(&spell[off as usize..off as usize + len as usize], id as u32);
            }
        }

        // The one-byte tokens: every byte's alphabet spelling must be a token or BPE cannot start there.
        let mut single = vec![FROZEN; 256];
        let mut key: Vec<u8> = Vec::with_capacity(3);
        for b in 0..256u32 {
            key.clear();
            bytealpha::push_cp_utf8(bytealpha::BYTE_TO_CP[b as usize], &mut key);
            single[b as usize] = by_spell.get(&spell, &key).unwrap_or(FROZEN);
        }

        // merges.txt: "left right" per line, rank = line index, a repeated pair takes the later rank, like the
        // oracle's dict assignment.
        let mtext = String::from_utf8(
            std::fs::read(dir.join("merges.txt"))
                .map_err(|e| format!("{}/merges.txt: {}", dir.display(), e))?,
        )
        .map_err(|e| format!("merges.txt is not UTF-8: {e}"))?;
        let mtext_norm = mtext.replace("\r\n", "\n");
        let mlines: Vec<&str> = mtext_norm.split('\n').collect();
        let mut ranks = PairMap::new(mlines.len());
        let mut merge_target: Vec<u32> = Vec::with_capacity(mlines.len());
        let mut scratch_key: Vec<u8> = Vec::new();
        for (i, line) in mlines.iter().enumerate() {
            let parts: Vec<&str> = line.split(' ').collect();
            if parts.len() != 2 {
                return Err(format!("merge {i} is not a pair: {line:?}"));
            }
            let lid = by_spell
                .get(&spell, parts[0].as_bytes())
                .ok_or_else(|| format!("merge {i} names a token outside the vocabulary: {line:?}"))?;
            let rid = by_spell
                .get(&spell, parts[1].as_bytes())
                .ok_or_else(|| format!("merge {i} names a token outside the vocabulary: {line:?}"))?;
            let (lo, ll) = spell_off[lid as usize];
            let (ro, rl) = spell_off[rid as usize];
            scratch_key.clear();
            scratch_key.extend_from_slice(&spell[lo as usize..lo as usize + ll as usize]);
            scratch_key.extend_from_slice(&spell[ro as usize..ro as usize + rl as usize]);
            merge_target.push(by_spell.get(&spell, &scratch_key).unwrap_or(FROZEN));
            ranks.insert(((lid as u64) << 32) | rid as u64, i as u32);
        }

        // Raw bytes per token: the alphabet spelling mapped back, or a special token's own UTF-8 when its text
        // leaves the alphabet. A non-special token with a character outside the alphabet makes the oracle raise;
        // the spelling's bytes are kept here instead (a real Qwen4 vocabulary never has one).
        let mut raw: Vec<u8> = Vec::with_capacity(n * 8);
        let mut raw_off: Vec<(u32, u32)> = vec![(0, 0); n];
        for id in 0..n {
            let (off, len) = spell_off[id];
            let span = &spell[off as usize..off as usize + len as usize];
            let rstart = raw.len() as u32;
            let mut q = 0usize;
            let mut off_alphabet = false;
            while q < span.len() {
                let (cp, next) = pretok::decode_cp(span, q);
                let byte = if (cp as usize) < 0x144 {
                    bytealpha::CP_TO_BYTE[cp as usize]
                } else {
                    u32::MAX
                };
                if byte == u32::MAX {
                    off_alphabet = true;
                    break;
                }
                raw.push(byte as u8);
                q = next;
            }
            if off_alphabet {
                raw.truncate(rstart as usize);
                raw.extend_from_slice(span);
            }
            raw_off[id] = (rstart, raw.len() as u32 - rstart);
        }

        Ok(Tokenizer {
            spell,
            raw,
            raw_off,
            types,
            by_spell,
            ranks,
            merge_target,
            single,
            lit,
            memo: HashMap::new(),
            scratch: Scratch {
                text: String::new(),
                spans: Vec::new(),
                cuts: Vec::new(),
                pieces: Vec::new(),
                mapped: Vec::new(),
                syms: Vec::new(),

            },
        })
    }

    /// Encode segments as (text, special) pairs. Special segments let token type 3/4 literals through; data
    /// segments never recognize them. Each segment is pre-tokenized on its own.
    pub fn encode<'a>(&mut self, segments: impl Iterator<Item = (&'a str, bool)>) -> Vec<u32> {
        let mut text = std::mem::take(&mut self.scratch.text);
        text.clear();
        let mut spans = std::mem::take(&mut self.scratch.spans);
        spans.clear();
        let mut cuts = std::mem::take(&mut self.scratch.cuts);
        cuts.clear();
        for (t, special) in segments {
            if !special && !t.is_empty() {
                spans.push((text.len(), text.len() + t.len()));
            }
            text.push_str(t);
            cuts.push(text.len());
        }
        // The oracle passes cuts[:-1]: the last segment end is the text end, never strictly inside a run.
        if !cuts.is_empty() {
            cuts.pop();
        }
        let mut out = Vec::new();
        self.encode_matching(&text, &spans, &cuts, &mut out);
        self.scratch.text = text;
        self.scratch.spans = spans;
        self.scratch.cuts = cuts;
        out
    }

    /// The raw bytes of one token; None when the id is outside the vocabulary (the oracle raises IndexError).
    pub fn token_bytes(&self, id: u32) -> Option<&[u8]> {
        let &(off, len) = self.raw_off.get(id as usize)?;
        Some(&self.raw[off as usize..off as usize + len as usize])
    }

    /// Drop the piece memo (the oracle clears `tok._piece_ids` the same way for cold runs).
    pub fn clear_memo(&mut self) {
        self.memo.clear();
    }

    // -------------------------------------------------------------- the algorithm

    fn encode_matching(
        &mut self,
        text: &str,
        spans: &[(usize, usize)],
        cuts: &[usize],
        out: &mut Vec<u32>,
    ) {
        let b = text.as_bytes();
        let mut pos = 0usize;
        let mut scan = 0usize;
        let mut j = 0usize; // span cursor, as the oracle's; match starts only grow
        while scan < b.len() {
            let Some((start, end, id)) = self.lit.find(b, scan) else { break };
            scan = end;
            // A match starting inside a data span stays ordinary text, but it is still consumed.
            while j < spans.len() && spans[j].1 <= start {
                j += 1;
            }
            if j < spans.len() && spans[j].0 <= start {
                continue;
            }
            if start > pos {
                self.encode_run(text, pos, start, cuts, out);
            }
            out.push(id);
            pos = end;
        }
        if pos < b.len() {
            self.encode_run(text, pos, b.len(), cuts, out);
        }
    }

    /// text[a:b] BPE-d, pre-tokenized afresh at each cut strictly inside (a, b).
    fn encode_run(&mut self, text: &str, a: usize, b: usize, cuts: &[usize], out: &mut Vec<u32>) {
        let lo = cuts.partition_point(|&c| c <= a); // bisect_right(cuts, a)
        let hi = cuts.partition_point(|&c| c < b); // bisect_left(cuts, b)
        let mut x = a;
        for &c in &cuts[lo..hi] {
            self.encode_plain(&text[x..c], out);
            x = c;
        }
        self.encode_plain(&text[x..b], out);
    }

    fn encode_plain(&mut self, text: &str, out: &mut Vec<u32>) {
        let mut pieces = std::mem::take(&mut self.scratch.pieces);
        pieces.clear();
        pretok::split(text, &mut pieces);
        let tb = text.as_bytes();
        for &(a, b) in &pieces {
            self.encode_piece(&tb[a as usize..b as usize], out);
        }
        self.scratch.pieces = pieces;
    }

    fn encode_piece(&mut self, piece: &[u8], out: &mut Vec<u32>) {
        if piece.len() <= MEMO_BYTES {
            if let Some(ids) = self.memo.get(piece) {
                out.extend_from_slice(ids);
                return;
            }
        }
        let got = self.bpe_piece(piece);
        if piece.len() <= MEMO_BYTES && self.memo.len() < MEMO_MAX {
            self.memo.insert(piece.to_vec(), got.clone());
        }
        out.extend_from_slice(&got);
    }

    fn bpe_piece(&mut self, piece: &[u8]) -> Vec<u32> {
        let mapped = &mut self.scratch.mapped;
        mapped.clear();
        bytealpha::map_to_alphabet(piece, mapped);
        // A piece that is a vocabulary entry is that token at once, unless the entry is a special token.
        if let Some(id) = self.by_spell.get(&self.spell, mapped) {
            if !matches!(self.types.get(id as usize), Some(3) | Some(4)) {
                return vec![id];
            }
        }
        let mut syms = std::mem::take(&mut self.scratch.syms);
        syms.clear();
        for &b in piece {
            let s = self.single[b as usize];
            if s == FROZEN {
                // The oracle raises KeyError here; ids are the only way out, so the run stops.
                panic!("byte {b:#04x} of a piece has no one-byte token: the vocabulary is not a full byte alphabet");
            }
            syms.push(s);
        }
        if syms.len() > MEMO_BYTES {
            self.bpe_heap(&mut syms);
        } else {
            self.bpe_scan(&mut syms);
        }
        let mut result = Vec::with_capacity(syms.len());
        for &s in &syms {
            if s == FROZEN {
                // The oracle raises KeyError here; ids are the only way out, so the run stops.
                panic!("BPE produced a token outside the vocabulary");
            }
            result.push(s);
        }
        self.scratch.syms = syms;
        result
    }

    /// The oracle's _bpe: lowest rank first, leftmost on a tie, rescanning after every merge.
    fn bpe_scan(&self, syms: &mut Vec<u32>) {
        while syms.len() > 1 {
            let mut best: Option<usize> = None;
            let mut best_rank = u32::MAX;
            for i in 0..syms.len() - 1 {
                let l = syms[i];
                let r = syms[i + 1];
                if l == FROZEN || r == FROZEN {
                    continue;
                }
                if let Some(rank) = self.ranks.get(((l as u64) << 32) | r as u64) {
                    if best_rank == u32::MAX || rank < best_rank {
                        best = Some(i);
                        best_rank = rank;
                    }
                }
            }
            let Some(best) = best else { break };
            syms[best] = self.merge_target[best_rank as usize];
            syms.remove(best + 1);
        }
    }

    /// The oracle's _bpe_heap: a linked list of symbols and a min-heap of (rank, position, left, right) pairs;
    /// stale pairs are skipped.
    fn bpe_heap(&self, syms: &mut Vec<u32>) {
        let n = syms.len();
        let mut nxt: Vec<i64> = (0..n)
            .map(|i| if i + 1 < n { i as i64 + 1 } else { -1 })
            .collect();
        let mut prv: Vec<i64> = (0..n).map(|i| i as i64 - 1).collect();
        let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<HeapEntry>> =
            std::collections::BinaryHeap::new();
        for i in 0..n - 1 {
            let l = syms[i];
            let r = syms[i + 1];
            if l == FROZEN || r == FROZEN {
                continue;
            }
            if let Some(rank) = self.ranks.get(((l as u64) << 32) | r as u64) {
                heap.push(std::cmp::Reverse(HeapEntry {
                    rank,
                    pos: i as i64,
                    left: l,
                    right: r,
                }));
            }
        }
        while let Some(std::cmp::Reverse(HeapEntry {
            rank,
            pos,
            left,
            right,
        })) = heap.pop()
        {
            let i = pos as usize;
            let j = nxt[i];
            if syms[i] != left || j < 0 || syms[j as usize] != right {
                continue; // stale: a symbol has merged since
            }
            syms[i] = self.merge_target[rank as usize];
            syms[j as usize] = MERGED;
            let k = nxt[j as usize];
            nxt[i] = k;
            if k >= 0 {
                prv[k as usize] = i as i64;
                let a = syms[i];
                let b = syms[k as usize];
                if a != FROZEN && b != FROZEN && b != MERGED {
                    if let Some(r2) = self.ranks.get(((a as u64) << 32) | b as u64) {
                        heap.push(std::cmp::Reverse(HeapEntry {
                            rank: r2,
                            pos: i as i64,
                            left: a,
                            right: b,
                        }));
                    }
                }
            }
            let p = prv[i];
            if p >= 0 {
                let a = syms[p as usize];
                let b = syms[i];
                if a != FROZEN && a != MERGED && b != FROZEN && b != MERGED {
                    if let Some(r2) = self.ranks.get(((a as u64) << 32) | b as u64) {
                        heap.push(std::cmp::Reverse(HeapEntry {
                            rank: r2,
                            pos: p,
                            left: a,
                            right: b,
                        }));
                    }
                }
            }
        }
        syms.retain(|&s| s != MERGED);
    }
}

// -------------------------------------------------------------- vocab.json and its strings

fn skip_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && (b[*i] == b' ' || b[*i] == b'\t' || b[*i] == b'\n' || b[*i] == b'\r') {
        *i += 1;
    }
}

/// One entry: the token id and the byte span of its key inside the spelling buffer.
type VocabSpan = (u32, usize, usize);

/// Scan vocab.json's object: entries as (id, key start, key end) byte spans, and the entry count. Escapes are
/// skipped, not decoded; the second pass decodes them into the spelling buffer.
fn parse_vocab_json(text: &str) -> Result<(Vec<VocabSpan>, usize), String> {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    let mut entries: Vec<VocabSpan> = Vec::new();
    skip_ws(b, &mut i);
    if i >= n || b[i] != b'{' {
        return Err("vocab.json is not a JSON object".to_string());
    }
    i += 1;
    let mut first = true;
    loop {
        skip_ws(b, &mut i);
        if i >= n {
            return Err("vocab.json ends inside the object".to_string());
        }
        if b[i] == b'}' {
            i += 1;
            break;
        }
        if !first {
            if b[i] != b',' {
                return Err(format!("vocab.json: expected ',' or '}}' at byte {i}"));
            }
            i += 1;
            skip_ws(b, &mut i);
            if i < n && b[i] == b'}' {
                return Err("vocab.json has a trailing comma".to_string());
            }
        }
        first = false;
        if b[i] != b'"' {
            return Err(format!("vocab.json: expected a key at byte {i}"));
        }
        i += 1;
        let key_start = i;
        loop {
            if i >= n {
                return Err("vocab.json: a key is not terminated".to_string());
            }
            let c = b[i];
            i += 1;
            if c == b'\\' {
                // Skip the escaped character; for \uXXXX the hex digits hold no quote or backslash, so the scan
                // still lands on the key's real closing quote.
                if i >= n {
                    return Err("vocab.json: a key ends with a backslash".to_string());
                }
                i += 1;
            } else if c == b'"' {
                break;
            }
        }
        let key_end = i - 1;
        skip_ws(b, &mut i);
        if i >= n || b[i] != b':' {
            return Err(format!("vocab.json: expected ':' at byte {i}"));
        }
        i += 1;
        skip_ws(b, &mut i);
        let num_start = i;
        while i < n && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == num_start {
            return Err(format!("vocab.json: expected an id at byte {num_start}"));
        }
        let id: u32 = text[num_start..i]
            .parse()
            .map_err(|_| format!("vocab.json: id out of range: {}", &text[num_start..i]))?;
        entries.push((id, key_start, key_end));
    }
    skip_ws(b, &mut i);
    if i != n {
        return Err(format!("vocab.json has trailing data at byte {i}"));
    }
    let count = entries.len();
    Ok((entries, count))
}

/// Decode one JSON string's inner bytes (between the quotes) into `out`, escapes and surrogate pairs included.
fn decode_json_string(b: &[u8], start: usize, end: usize, out: &mut Vec<u8>) -> Result<(), String> {
    let mut i = start;
    while i < end {
        let c = b[i];
        i += 1;
        match c {
            b'"' => return Err("vocab.json: an unescaped quote inside a key".to_string()),
            b'\\' => {
                if i >= end {
                    return Err("vocab.json: a key ends with a backslash".to_string());
                }
                let e = b[i];
                i += 1;
                match e {
                    b'"' | b'\\' | b'/' => out.push(e),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0C),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'u' => {
                        let cp = parse_hex4(b, &mut i, end)?;
                        if (0xD800..=0xDBFF).contains(&cp) {
                            if i + 1 < end && b[i] == b'\\' && b[i + 1] == b'u' {
                                i += 2;
                                let lo = parse_hex4(b, &mut i, end)?;
                                if !(0xDC00..=0xDFFF).contains(&lo) {
                                    return Err("vocab.json: a surrogate pair with a bad low half".to_string());
                                }
                                let full = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                bytealpha::push_cp_utf8(full, out);
                            } else {
                                return Err("vocab.json: a lone high surrogate".to_string());
                            }
                        } else if (0xDC00..=0xDFFF).contains(&cp) {
                            return Err("vocab.json: a lone low surrogate".to_string());
                        } else {
                            bytealpha::push_cp_utf8(cp, out);
                        }
                    }
                    _ => return Err(format!("vocab.json: bad escape \\{}", e as char)),
                }
            }
            _ => out.push(c),
        }
    }
    Ok(())
}

fn parse_hex4(b: &[u8], i: &mut usize, end: usize) -> Result<u32, String> {
    if *i + 4 > end {
        return Err("vocab.json: a \\u escape is short".to_string());
    }
    let mut v = 0u32;
    for k in 0..4 {
        let c = b[*i + k];
        let d = match c {
            b'0'..=b'9' => (c - b'0') as u32,
            b'a'..=b'f' => (c - b'a' + 10) as u32,
            b'A'..=b'F' => (c - b'A' + 10) as u32,
            _ => return Err("vocab.json: a \\u escape has a bad digit".to_string()),
        };
        v = (v << 4) | d;
    }
    *i += 4;
    Ok(v)
}
