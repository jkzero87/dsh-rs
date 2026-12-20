//! Open-addressing maps for the tokenizer's hot lookups: token spellings (keys are slices of one big buffer) and
//! merge pairs (keys are packed (left << 32) | right token ids). Linear probing, no allocation after load.

/// Fx-style hash over bytes (rustc-hash's finalizer with a rotate), good enough for these keys.
pub(crate) fn fx_hash(bytes: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h = bytes.len() as u64;
    let mut chunks = bytes.chunks_exact(8);
    for c in chunks.by_ref() {
        h = (h ^ u64::from_le_bytes(c.try_into().unwrap()))
            .wrapping_mul(K)
            .rotate_left(5);
    }
    let mut tail = 0u64;
    for &b in chunks.remainder() {
        tail = (tail << 8) | b as u64;
    }
    (h ^ tail).wrapping_mul(K)
}

#[inline]
fn pair_hash(key: u64) -> usize {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    ((key.wrapping_mul(K) >> 32) ^ key) as usize
}

const EMPTY: u32 = u32::MAX;

/// spelling bytes (a slice of the token-spelling buffer) -> token id.
pub(crate) struct SpanMap {
    offs: Vec<u32>,
    lens: Vec<u32>,
    ids: Vec<u32>,
    mask: usize,
}

impl SpanMap {
    /// Capacity for `n` entries: the table is the next power of two of twice `n`, so loads stay near 0.5.
    pub fn new(n: usize) -> Self {
        let cap = (n.saturating_mul(2)).next_power_of_two().max(16);
        SpanMap {
            offs: vec![0; cap],
            lens: vec![EMPTY; cap],
            ids: vec![0; cap],
            mask: cap - 1,
        }
    }

    /// Insert or replace. Returns false when the spelling is already present with a different id.
    pub fn insert(&mut self, buf: &[u8], off: u32, len: u32, id: u32) -> bool {
        let key = &buf[off as usize..off as usize + len as usize];
        let mut i = (fx_hash(key) as usize) & self.mask;
        loop {
            if self.lens[i] == EMPTY {
                self.offs[i] = off;
                self.lens[i] = len;
                self.ids[i] = id;
                return true;
            }
            if self.lens[i] == len
                && &buf[self.offs[i] as usize..self.offs[i] as usize + len as usize] == key
            {
                if self.ids[i] == id {
                    return true;
                }
                return false;
            }
            i = (i + 1) & self.mask;
        }
    }

    pub fn get(&self, buf: &[u8], key: &[u8]) -> Option<u32> {
        let mut i = (fx_hash(key) as usize) & self.mask;
        loop {
            let len = self.lens[i];
            if len == EMPTY {
                return None;
            }
            if len as usize == key.len()
                && &buf[self.offs[i] as usize..self.offs[i] as usize + len as usize] == key
            {
                return Some(self.ids[i]);
            }
            i = (i + 1) & self.mask;
        }
    }
}

/// packed merge pair (left << 32 | right) -> rank. Insert replaces, like the oracle's dict assignment.
pub(crate) struct PairMap {
    keys: Vec<u64>,
    vals: Vec<u32>,
    mask: usize,
}

const PEMPTY: u64 = u64::MAX;

impl PairMap {
    pub fn new(n: usize) -> Self {
        let cap = (n.saturating_mul(2)).next_power_of_two().max(16);
        PairMap {
            keys: vec![PEMPTY; cap],
            vals: vec![0; cap],
            mask: cap - 1,
        }
    }

    pub fn insert(&mut self, key: u64, val: u32) {
        let mut i = pair_hash(key) & self.mask;
        loop {
            if self.keys[i] == PEMPTY {
                self.keys[i] = key;
                self.vals[i] = val;
                return;
            }
            if self.keys[i] == key {
                self.vals[i] = val;
                return;
            }
            i = (i + 1) & self.mask;
        }
    }

    pub fn get(&self, key: u64) -> Option<u32> {
        let mut i = pair_hash(key) & self.mask;
        loop {
            if self.keys[i] == PEMPTY {
                return None;
            }
            if self.keys[i] == key {
                return Some(self.vals[i]);
            }
            i = (i + 1) & self.mask;
        }
    }
}