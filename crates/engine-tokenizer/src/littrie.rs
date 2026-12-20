//! A trie of the special-token literals (token types 3 and 4), for the leftmost-longest matching the oracle's
//! longest-first regex alternation does: at each position the deepest marked node is the longest literal that
//! starts there. `first` is a 256-byte fast reject so ordinary text scans with one table lookup per byte.

use crate::pretok::decode_cp;

const NO_END: u32 = u32::MAX;

pub(crate) struct LitTrie {
    first: [bool; 256],
    // node -> (code point, child node), in insertion order; a node has few children.
    edges: Vec<Vec<(u32, u32)>>,
    end_id: Vec<u32>,
}

impl LitTrie {
    pub fn new() -> Self {
        LitTrie {
            first: [false; 256],
            edges: vec![Vec::new()],
            end_id: vec![NO_END],
        }
    }

    /// Insert a literal's text with its token id. Text must be valid UTF-8 and non-empty.
    pub fn insert(&mut self, text: &[u8], id: u32) {
        let mut node = 0usize;
        for ch in std::str::from_utf8(text).expect("a token's text is UTF-8").chars() {
            let cp = ch as u32;
            let mut next = NO_END;
            for &(c, nd) in &self.edges[node] {
                if c == cp {
                    next = nd;
                    break;
                }
            }
            if next == NO_END {
                next = self.edges.len() as u32;
                self.edges.push(Vec::new());
                self.end_id.push(NO_END);
                self.edges[node].push((cp, next));
            }
            node = next as usize;
        }
        self.end_id[node] = id;
        if let Some(&b) = text.first() {
            self.first[b as usize] = true;
        }
    }

    /// The leftmost match at or after `from`: (start, end, token id). The longest literal at the start position.
    pub fn find(&self, b: &[u8], from: usize) -> Option<(usize, usize, u32)> {
        let mut p = from;
        while p < b.len() {
            if !self.first[b[p] as usize] {
                p += 1;
                continue;
            }
            // Walk from p; every step stays on a character boundary because the text is valid UTF-8 and literal
            // prefixes are prefixes of valid UTF-8.
            let mut node = 0usize;
            let mut q = p;
            let mut best: Option<(usize, u32)> = None;
            while q < b.len() {
                let (cp, next) = decode_cp(b, q);
                let mut child = NO_END;
                for &(c, nd) in &self.edges[node] {
                    if c == cp {
                        child = nd;
                        break;
                    }
                }
                if child == NO_END {
                    break;
                }
                node = child as usize;
                q = next;
                if self.end_id[node] != NO_END {
                    best = Some((q, self.end_id[node]));
                }
            }
            if let Some((end, id)) = best {
                return Some((p, end, id));
            }
            p += 1;
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_literals_longest_wins() {
        let mut t = LitTrie::new();
        t.insert(b"<|end|>", 21);
        t.insert(b"<|end|>of|>", 22);
        t.insert(b"zz", 25);
        assert_eq!(t.find(b"<|end|>of|>", 0), Some((0, 11, 22)));
        assert_eq!(t.find(b"<|end|>", 0), Some((0, 7, 21)));
        assert_eq!(t.find(b"x<|end|>y", 0), Some((1, 8, 21)));
        assert_eq!(t.find(b"zzz", 0), Some((0, 2, 25)));
        assert_eq!(t.find(b"<|\xf0\x90\x80\x80|>", 0), None); // not inserted
        assert_eq!(t.find(b"no literals here", 0), None);
    }
}
