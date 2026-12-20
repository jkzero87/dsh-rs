//! The qwen35 pre-tokenizer split, ported rule by rule from Basalt's pretok_qwen35.cpp (which is the same split
//! as the QWEN35_PATTERN regex, by hand). The character classes come from src/classes.rs, generated from the
//! oracle's regex module view of \p{L}, \p{M}, \p{N} and \s. Pieces are byte ranges of the input, in order.
//!
//! The regex, for reference:
//!   (?:'[sS]|'[tT]|'[rR][eE]|'[vV][eE]|'[mM]|'[lL][lL]|'[dD])   contractions
//!   |[^\r\n\p{L}\p{N}]?[\p{L}\p{M}]+                              optional prefix + letter/mark run
//!   |\p{N}                                                        one digit
//!   | ?[^\s\p{L}\p{M}\p{N}]+[\r\n]*                               optional space + other run + CRLF
//!   |\s*[\r\n]+                                                   whitespace ending in CRLF
//!   |\s+(?!\S)                                                    whitespace before more whitespace (all but the last)
//!   |\s+                                                          remaining whitespace
//!
//! The C++ guards the rule-4 run with `if (probe_fl)`; there probe_fl is nonzero for every in-range code point
//! (undefined categories still carry a flag bit), so it only ever skipped a run past the end of the text, where
//! the run loop is a no-op anyway. The port drops the guard for the same reason; the `pos < size` conditions do
//! that work.

use crate::classes::{is_letter, is_mark, is_number, is_space};

const F_L: u8 = 1;
const F_M: u8 = 2;
const F_N: u8 = 4;
const F_S: u8 = 8;
const F_LETTER_OR_MARK: u8 = F_L | F_M;
const F_NOT_PUNCT: u8 = F_S | F_L | F_M | F_N;

#[inline]
fn flags(cp: u32) -> u8 {
    let mut f = 0u8;
    if is_letter(cp) {
        f |= F_L;
    }
    if is_mark(cp) {
        f |= F_M;
    }
    if is_number(cp) {
        f |= F_N;
    }
    if is_space(cp) {
        f |= F_S;
    }
    f
}

/// Decode the UTF-8 character at `i`; `s` is valid UTF-8 and `i` a character boundary. Returns (code point, next).
#[inline]
pub(crate) fn decode_cp(s: &[u8], i: usize) -> (u32, usize) {
    let b0 = s[i];
    if b0 < 0x80 {
        (b0 as u32, i + 1)
    } else if b0 < 0xE0 {
        (
            ((b0 as u32 & 0x1F) << 6) | (s[i + 1] as u32 & 0x3F),
            i + 2,
        )
    } else if b0 < 0xF0 {
        (
            ((b0 as u32 & 0x0F) << 12)
                | ((s[i + 1] as u32 & 0x3F) << 6)
                | (s[i + 2] as u32 & 0x3F),
            i + 3,
        )
    } else {
        (
            ((b0 as u32 & 0x07) << 18)
                | ((s[i + 1] as u32 & 0x3F) << 12)
                | ((s[i + 2] as u32 & 0x3F) << 6)
                | (s[i + 3] as u32 & 0x3F),
            i + 4,
        )
    }
}

#[inline]
fn push(out: &mut Vec<(u32, u32)>, from: usize, to: usize) {
    if to > from {
        out.push((from as u32, to as u32));
    }
}

/// Split `text` into pre-tokenizer pieces; each piece is an inclusive-start, exclusive-end byte range.
pub fn split(text: &str, out: &mut Vec<(u32, u32)>) {
    let s = text.as_bytes();
    let size = s.len();
    let mut prev_end = 0usize;
    let mut pos = 0usize;
    while pos < size {
        let (cp, cur_next) = decode_cp(s, pos);
        let fl = flags(cp);

        // Rule 1: (?i:'s|'t|'re|'ve|'m|'ll|'d). The C++ reads raw bytes after the quote; a multi-byte character
        // there has a lead byte >= 0xC2, which ascii_lower leaves alone, so no contraction matches. Same here.
        if cp == b'\'' as u32 && cur_next < size {
            let c1 = (s[cur_next] as char).to_ascii_lowercase() as u32;
            if c1 == u32::from(b's') || c1 == u32::from(b't') || c1 == u32::from(b'm') || c1 == u32::from(b'd') {
                pos = cur_next + 1;
                push(out, prev_end, pos);
                prev_end = pos;
                continue;
            }
            if cur_next + 1 < size {
                let c2 = (s[cur_next + 1] as char).to_ascii_lowercase() as u32;
                if (c1 == u32::from(b'r') && c2 == u32::from(b'e'))
                    || (c1 == u32::from(b'v') && c2 == u32::from(b'e'))
                    || (c1 == u32::from(b'l') && c2 == u32::from(b'l'))
                {
                    pos = cur_next + 2;
                    push(out, prev_end, pos);
                    prev_end = pos;
                    continue;
                }
            }
        }

        // Rule 2: [^\r\n\p{L}\p{N}]?[\p{L}\p{M}]+. The optional prefix is any one character except CR, LF, letters
        // and numbers; when it is absent the current character must be a letter or mark.
        if cp != u32::from(b'\r') && cp != u32::from(b'\n') && (fl & F_N) == 0 {
            let mut run = 0usize;
            if fl & F_LETTER_OR_MARK != 0 {
                run = cur_next;
            } else if cur_next < size {
                let (ncp, nnext) = decode_cp(s, cur_next);
                if flags(ncp) & F_LETTER_OR_MARK != 0 {
                    run = nnext;
                }
            }
            if run != 0 {
                pos = run;
                while pos < size {
                    let (pcp, pnext) = decode_cp(s, pos);
                    if flags(pcp) & F_LETTER_OR_MARK == 0 {
                        break;
                    }
                    pos = pnext;
                }
                push(out, prev_end, pos);
                prev_end = pos;
                continue;
            }
        }

        // Rule 3: \p{N}, one digit at a time.
        if fl & F_N != 0 {
            pos = cur_next;
            push(out, prev_end, pos);
            prev_end = pos;
            continue;
        }

        // Rule 4: ' '?[^\s\p{L}\p{M}\p{N}]+[\r\n]*. When the current character is a space, the run is probed at
        // the next character; any other non-space, non-letter, non-number character starts the run itself.
        let (probe_next, probe_fl) = if cp == u32::from(b' ') {
            if cur_next < size {
                let (pcp, pnext) = decode_cp(s, cur_next);
                (pnext, flags(pcp))
            } else {
                (size, 0)
            }
        } else {
            (cur_next, fl)
        };
        if probe_fl & F_NOT_PUNCT == 0 {
            pos = probe_next;
            while pos < size {
                let (pcp, pnext) = decode_cp(s, pos);
                if flags(pcp) & F_NOT_PUNCT != 0 {
                    break;
                }
                pos = pnext;
            }
            while pos < size && (s[pos] == b'\r' || s[pos] == b'\n') {
                pos += 1;
            }
            push(out, prev_end, pos);
            prev_end = pos;
            continue;
        }

        // Rules 5-7 over the whitespace run: \s*[\r\n]+, then \s+(?!\S) (all but the last character, only when
        // another whitespace character follows the run), then \s+.
        let mut ws_pos = pos;
        let mut prev_ws_pos = pos;
        let mut last_end_rn = 0usize;
        let mut num_ws = 0usize;
        while ws_pos < size {
            let (wcp, wnext) = if ws_pos == pos {
                (cp, cur_next)
            } else {
                decode_cp(s, ws_pos)
            };
            if flags(wcp) & F_S == 0 {
                break;
            }
            prev_ws_pos = ws_pos;
            ws_pos = wnext;
            if wcp == u32::from(b'\r') || wcp == u32::from(b'\n') {
                last_end_rn = ws_pos;
            }
            num_ws += 1;
        }
        if last_end_rn > 0 {
            pos = last_end_rn;
            push(out, prev_end, pos);
            prev_end = pos;
            continue;
        }
        if num_ws > 1 && ws_pos < size {
            pos = prev_ws_pos;
            push(out, prev_end, pos);
            prev_end = pos;
            continue;
        }
        if num_ws > 0 {
            pos = ws_pos;
            push(out, prev_end, pos);
            prev_end = pos;
            continue;
        }

        // Unreachable for any input the classes cover (every code point is L, M, N, whitespace or "other", and
        // "other" is taken by rule 2 or 4); kept as the C++ keeps it: consume one character.
        pos = cur_next;
        push(out, prev_end, pos);
        prev_end = pos;
    }
}