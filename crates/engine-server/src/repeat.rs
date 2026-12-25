//! When a thought only repeats itself: the policy `w200 n3 <0.75 x2` of tools/think_stop.py (its comparison over
//! the logs is in RESULTS.md). The two must cut at the same character.

use std::collections::{HashMap, HashSet};

/// Words in a window.
const WINDOW: usize = 200;
/// Words in a run.
const RUN: usize = 3;
/// A window is poor when less than this share of its runs is new against the thought before it.
const NEW_SHARE: f64 = 0.75;
/// The poor windows in a row that make a repeating thought.
const POOR: usize = 2;
/// No thought is called repeating before this many characters.
const FLOOR: usize = 6000;

/// Watches one thought as it grows.
#[derive(Default)]
pub struct Repeats {
    /// The word being read: it counts once a character ends it.
    word: String,
    /// The last RUN - 1 words of the window before, then this window's.
    words: Vec<u32>,
    /// Words in this window.
    count: usize,
    ids: HashMap<String, u32>,
    seen: HashSet<[u32; RUN]>,
    chars: usize,
    /// The shares of the poor windows in a row, the last ones.
    poor: Vec<f64>,
    found: Option<Vec<f64>>,
}

impl Repeats {
    /// Reads the thought's next characters.
    pub fn push(&mut self, text: &str) {
        if self.found.is_some() {
            return;
        }
        for c in text.chars() {
            if c.is_alphanumeric() || c == '_' {
                self.word.extend(c.to_lowercase());
            } else if !self.word.is_empty() {
                self.end_word();
                if self.found.is_some() {
                    return;
                }
            }
            self.chars += 1;
        }
    }

    /// The new shares of the windows that proved the repetition, once there are enough of them.
    pub fn found(&self) -> Option<&[f64]> {
        self.found.as_deref()
    }

    fn end_word(&mut self) {
        let next = self.ids.len() as u32;
        let id = *self.ids.entry(std::mem::take(&mut self.word)).or_insert(next);
        self.words.push(id);
        self.count += 1;
        if self.count == WINDOW {
            self.end_window();
        }
    }

    fn end_window(&mut self) {
        let runs: Vec<[u32; RUN]> = self.words.windows(RUN).map(|w| [w[0], w[1], w[2]]).collect();
        let new = runs.iter().filter(|run| !self.seen.contains(*run)).count();
        let share = new as f64 / runs.len() as f64;
        self.seen.extend(runs);
        self.words.drain(..self.words.len() - (RUN - 1));
        self.count = 0;
        if share < NEW_SHARE {
            self.poor.push(share);
        } else {
            self.poor.clear();
        }
        if self.poor.len() >= POOR && self.chars >= FLOOR {
            self.found = Some(self.poor.split_off(self.poor.len() - POOR));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The characters read when the repetition was found, feeding `text` in pieces of `size` characters.
    fn cut(text: &str, size: usize) -> Option<usize> {
        let mut repeats = Repeats::default();
        let chars: Vec<char> = text.chars().collect();
        for piece in chars.chunks(size) {
            repeats.push(&piece.iter().collect::<String>());
        }
        repeats.found().map(|_| repeats.chars)
    }

    /// The cut points are the ones tools/think_stop.py gives for the same texts, whatever the pieces.
    #[test]
    fn cuts_where_the_tool_cuts() {
        let adds: String = (0..4000).map(|i| format!("w{i} ")).collect();
        let repeats = "Let me check the café again, once more. ".repeat(400);
        let both = format!("{}{repeats}", &adds[..9000]);
        for size in [1, 7, 5000] {
            assert_eq!(cut(&adds, size), None);
            assert_eq!(cut(&repeats, size), Some(REPEATS_CUT));
            assert_eq!(cut(&both, size), Some(BOTH_CUT));
        }
    }

    const REPEATS_CUT: usize = 6998;
    const BOTH_CUT: usize = 11572;
}
