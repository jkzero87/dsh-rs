//! A text-copy drafter: a port of Basalt's `suffix_drafter.cpp` (MIT License, Copyright (c) 2026 Jesús Gulfo).
//!
//! Proposes the tokens that followed the longest earlier occurrence of the sequence's current suffix. When the output
//! quotes its input the continuation is usually exact, and a verify pass accepts many tokens at once. It needs no
//! model. Every trigram of the history maps to its WAYS most recent end positions, and so does every LONG_ORDER-gram
//! in a second table; a proposal checks the candidates of both, extends each match backwards up to MAX_MATCH, and
//! takes the longest (most recent on ties). Matches shorter than MIN_MATCH propose nothing. A generation that quotes
//! its input follows one source position for hundreds of tokens, so the drafter keeps the position its last proposal
//! read from and reads on from it while the history keeps reproducing it. Sync, prepared copies, series and grammar
//! are left out; this is the index and its proposal only.

use std::collections::HashMap;

/// End positions kept per key, most recent first.
const WAYS: usize = 8;
/// Length of the long key.
const LONG_ORDER: usize = 8;
/// Shortest match that proposes.
const MIN_MATCH: usize = 3;
/// Longest match considered.
const MAX_MATCH: usize = 32;

/// The same finalizer Basalt's `mix` uses, so a key collides exactly as the C++ one does.
fn mix(x: u64) -> u64 {
    let mut x = x;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51afd7ed558ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ceb9fe1a85ec53);
    x ^ (x >> 33)
}

/// One key's end positions, most recent first.
#[derive(Debug, Clone, Copy)]
struct Slot {
    pos: [u32; WAYS],
    n: u8,
}

impl Slot {
    fn new() -> Self {
        Slot { pos: [0; WAYS], n: 0 }
    }
}

/// Shift the positions up one and put `end` in front, keeping the WAYS newest.
fn push(map: &mut HashMap<u64, Slot>, key: u64, end: usize) {
    let s = map.entry(key).or_insert_with(Slot::new);
    for w in (1..WAYS).rev() {
        s.pos[w] = s.pos[w - 1];
    }
    s.pos[0] = end as u32;
    if (s.n as usize) < WAYS {
        s.n += 1;
    }
}

#[derive(Debug)]
pub struct Lookup {
    hist: Vec<i32>,
    table: HashMap<u64, Slot>,
    long: HashMap<u64, Slot>,
    /// Where the last proposal read from: the index in `hist` of the next expected continuation token, advanced one
    /// per accepted token by `append` and re-verified backwards by every proposal. 0 means no active cursor.
    cursor_next: usize,
}

impl Lookup {
    pub fn new() -> Self {
        Lookup { hist: Vec::new(), table: HashMap::new(), long: HashMap::new(), cursor_next: 0 }
    }

    pub fn reset(&mut self) {
        self.hist.clear();
        self.table.clear();
        self.long.clear();
        self.cursor_next = 0;
    }

    /// The trigram ending at `end`: the hash of the last three tokens, never 0.
    fn key_at(&self, end: usize) -> u64 {
        let a = self.hist[end - 2] as u32 as u64;
        let b = self.hist[end - 1] as u32 as u64;
        let c = self.hist[end] as u32 as u64;
        mix(a.wrapping_mul(0x9E3779B97F4A7C15) ^ mix(b.wrapping_add(0x632BE59BD9B4E019)) ^ (c << 1)) | 1
    }

    /// The LONG_ORDER-gram ending at `end`: the hash of the last eight tokens, never 0.
    fn long_key_at(&self, end: usize) -> u64 {
        let mut h: u64 = 0x9E3779B97F4A7C15;
        for i in 0..LONG_ORDER {
            h = mix(h ^ self.hist[end - i] as u32 as u64).wrapping_add(i as u64);
        }
        h | 1
    }

    pub fn append(&mut self, tokens: &[i32]) {
        for &t in tokens {
            // The appended token is the source's next token while the generation follows it; one token off and the
            // cursor no longer names a source, so it goes. Compared before the push: at a lag of one the cursor sits
            // on the token just pushed, not on the source position it left.
            if self.cursor_next != 0 {
                if self.cursor_next < self.hist.len() && self.hist[self.cursor_next] == t {
                    self.cursor_next += 1;
                } else {
                    self.cursor_next = 0;
                }
            }
            self.hist.push(t);
            let end = self.hist.len() - 1;
            if end < 2 {
                continue;
            }
            let key = self.key_at(end);
            push(&mut self.table, key, end);
            if end >= LONG_ORDER - 1 {
                let lkey = self.long_key_at(end);
                push(&mut self.long, lkey, end);
            }
        }
    }

    /// Aligns the index with `tokens`: when the current history is a prefix of `tokens` it appends only the rest,
    /// else it resets and appends everything. In both cases the cursor goes: the new tokens start a history the
    /// last proposal never read from.
    pub fn sync(&mut self, tokens: &[i32]) {
        if tokens.starts_with(&self.hist[..]) {
            self.append(&tokens[self.hist.len()..]);
        } else {
            self.reset();
            self.append(tokens);
        }
        self.cursor_next = 0;
    }

    /// Clear `out` and fill it with the tokens that followed the longest earlier occurrence of the current suffix;
    /// returns the match length (0 = no proposal). Idempotent: repeated calls without an `append` return the same.
    pub fn propose(&mut self, max: usize, out: &mut Vec<i32>) -> usize {
        out.clear();
        let n = self.hist.len();
        if n < 4 || max == 0 {
            return 0;
        }
        let cur = n - 1;
        // Read on from the position the last proposal used while the history still reproduces it: no search, and no
        // chance of answering with another occurrence of the same suffix. The source has to still clear MIN_MATCH.
        if self.cursor_next != 0 && self.cursor_next <= cur {
            let mut len = 0;
            while len < MAX_MATCH
                && self.cursor_next > len
                && self.hist[self.cursor_next - 1 - len] == self.hist[cur - len]
            {
                len += 1;
            }
            if len >= MIN_MATCH {
                let mut q = self.cursor_next;
                while q <= cur && out.len() < max {
                    out.push(self.hist[q]);
                    q += 1;
                }
                return len;
            }
            self.cursor_next = 0;
        }
        // The trigram slot holds only the newest repeats of a common trigram; the long slot keeps the repeats of the
        // last LONG_ORDER tokens, so an older source of a quoted stretch survives there. Longest match wins, the long
        // slot's first, and within a slot the newest position first, so ties keep the newer.
        let long_key = if n >= LONG_ORDER { Some(self.long_key_at(cur)) } else { None };
        let tri_key = self.key_at(cur);
        let mut best_end = 0usize;
        let mut best_len = 0usize;
        if let Some(lk) = long_key {
            if let Some(s) = self.long.get(&lk) {
                for &pos32 in s.pos.iter().take(s.n as usize) {
                    let p = pos32 as usize;
                    if p >= cur {
                        continue;
                    }
                    let len = self.match_len(p, cur);
                    if len > best_len {
                        best_len = len;
                        best_end = p;
                    }
                }
            }
        }
        if let Some(s) = self.table.get(&tri_key) {
            for &pos32 in s.pos.iter().take(s.n as usize) {
                let p = pos32 as usize;
                if p >= cur {
                    continue;
                }
                let len = self.match_len(p, cur);
                if len > best_len {
                    best_len = len;
                    best_end = p;
                }
            }
        }
        if best_len < MIN_MATCH {
            self.cursor_next = 0;
            return 0;
        }
        // The next round reads on from where this proposal starts: append hands back hist[best_end + 1] first, so the
        // cursor advances one token per accepted one while the history reproduces the source.
        self.cursor_next = best_end + 1;
        let mut q = best_end + 1;
        while q <= cur && out.len() < max {
            out.push(self.hist[q]);
            q += 1;
        }
        best_len
    }

    /// How far the match ending at `p` reaches back while it equals the match ending at `cur`.
    fn match_len(&self, p: usize, cur: usize) -> usize {
        let mut len = 0;
        while len < MAX_MATCH && len <= p && self.hist[p - len] == self.hist[cur - len] {
            len += 1;
        }
        len
    }
}

impl Default for Lookup {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_repeat_gives_zero() {
        let mut l = Lookup::new();
        l.append(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        let mut out = Vec::new();
        assert_eq!(l.propose(7, &mut out), 0);
        assert!(out.is_empty());
    }

    #[test]
    fn repeated_passage_gives_continuation() {
        let mut l = Lookup::new();
        let passage = [10, 11, 12, 13, 14, 15, 16, 17, 18, 19];
        l.append(&passage);
        l.append(&[10, 11, 12, 13, 14]);
        let mut out = Vec::new();
        let m = l.propose(7, &mut out);
        assert_eq!(m, 5);
        assert_eq!(&out[..5], &[15, 16, 17, 18, 19]);
    }

    #[test]
    fn longest_match_wins_over_newer_shorter() {
        // [4,5,6] occurs at index 5 preceded by [1,2,3] (a long source, match 6) and at index 9 preceded by [9] (a
        // newer source, match 3). The current suffix [4,5,6] is preceded by [1,2,3], so the older long source wins.
        let mut l = Lookup::new();
        l.append(&[1, 2, 3, 4, 5, 6, 9, 4, 5, 6, 1, 2, 3, 4, 5, 6]);
        let mut out = Vec::new();
        let m = l.propose(7, &mut out);
        assert_eq!(m, 6);
        // The older source ends at index 5, so the continuation starts at hist[6] = 9, not at the newer source's 1.
        assert_eq!(out, [9, 4, 5, 6, 1, 2, 3]);
    }

    #[test]
    fn newest_wins_on_ties() {
        // [7,8,9] occurs at index 3 preceded by [2] and at index 7 preceded by [3]; the current suffix is preceded by
        // [1], so both earlier sources match only the trigram (length 3) and the newer one (index 7) is the source.
        let mut l = Lookup::new();
        l.append(&[2, 7, 8, 9, 3, 7, 8, 9, 1, 7, 8, 9]);
        let mut out = Vec::new();
        let m = l.propose(7, &mut out);
        assert_eq!(m, 3);
        // The newer source ends at index 7, so the continuation starts at hist[8] = 1; the older would start at 3.
        assert_eq!(out, [1, 7, 8, 9]);
    }

    #[test]
    fn cursor_stays_on_its_source() {
        let mut l = Lookup::new();
        let passage: Vec<i32> = (1..=20).collect();
        l.append(&passage);
        l.append(&[1, 2, 3, 4, 5]);
        let mut out = Vec::new();
        let m = l.propose(7, &mut out);
        assert_eq!(m, 5);
        assert_eq!(out, [6, 7, 8, 9, 10, 11, 12]);
        // Feed the first two proposed tokens: the cursor stays on the first passage and reads on from it.
        l.append(&out[..2]);
        let mut out2 = Vec::new();
        let m2 = l.propose(7, &mut out2);
        assert_eq!(out2, [8, 9, 10, 11, 12, 13, 14]);
        assert!(m2 >= 3);
    }

    #[test]
    fn two_proposes_without_append_are_the_same() {
        let mut l = Lookup::new();
        let passage = [10, 11, 12, 13, 14, 15, 16, 17];
        l.append(&passage);
        l.append(&[10, 11, 12]);
        let mut a = Vec::new();
        let mut b = Vec::new();
        let ma = l.propose(7, &mut a);
        let mb = l.propose(7, &mut b);
        assert_eq!(ma, mb);
        assert_eq!(a, b);
    }

    #[test]
    fn reset_forgets_everything() {
        let mut l = Lookup::new();
        let passage = [10, 11, 12, 13, 14, 15, 16, 17];
        l.append(&passage);
        l.append(&[10, 11, 12]);
        let mut out = Vec::new();
        assert!(l.propose(7, &mut out) >= 3);
        l.reset();
        l.append(&[10, 11, 12]);
        let mut out2 = Vec::new();
        assert_eq!(l.propose(7, &mut out2), 0);
        assert!(out2.is_empty());
    }

    #[test]
    fn sync_extending_gives_the_same_as_a_fresh_index() {
        // The history [9,1,2,3,4,5,6,7,8,1,2,3,4,5] is a prefix of tokens: sync appends only [6,7,8,1,2,3,4,5]
        // and clears the cursor the propose below set (it sits on the source ending at index 5). The proposals
        // then match a fresh index over the same tokens.
        let tokens = [9, 1, 2, 3, 4, 5, 6, 7, 8, 1, 2, 3, 4, 5, 6, 7, 8, 1, 2, 3, 4, 5];
        let mut old = Lookup::new();
        old.append(&tokens[..14]);
        let mut before = Vec::new();
        assert_eq!(old.propose(7, &mut before), 5);
        assert_eq!(before, [6, 7, 8, 1, 2, 3, 4]);
        old.sync(&tokens);
        let mut out = Vec::new();
        let m = old.propose(7, &mut out);
        let mut fresh = Lookup::new();
        fresh.append(&tokens);
        let mut out2 = Vec::new();
        let m2 = fresh.propose(7, &mut out2);
        assert_eq!(m, m2);
        assert_eq!(out, out2);
        assert!(m >= 3);
    }

    #[test]
    fn sync_a_different_history_resets() {
        // The new history does not continue the old one: sync resets and appends everything, so the proposals
        // match a fresh index over the new tokens alone.
        let mut old = Lookup::new();
        old.append(&[10, 11, 12, 13, 14, 15, 16, 17]);
        old.append(&[10, 11, 12]);
        let mut before = Vec::new();
        assert!(old.propose(7, &mut before) >= 3);
        let tokens = [90, 91, 92, 93, 94, 90, 91, 92];
        old.sync(&tokens);
        let mut out = Vec::new();
        let m = old.propose(7, &mut out);
        let mut fresh = Lookup::new();
        fresh.append(&tokens);
        let mut out2 = Vec::new();
        let m2 = fresh.propose(7, &mut out2);
        assert_eq!(m, m2);
        assert_eq!(out, out2);
        assert!(m >= 3, "the new history quotes itself");
        assert_eq!(out, [93, 94, 90, 91, 92]);
    }
}