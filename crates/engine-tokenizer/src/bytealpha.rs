//! The GPT-2 byte alphabet: bytes 33..126, 161..172, 174..255 map to themselves, the other 68 are shifted to
//! 256+n in order (the same order Basalt's `bytes_to_unicode` produces). `vocab.json` spells every non-special
//! token in this alphabet; a piece's bytes are mapped through it before BPE, and token ids are mapped back
//! through `cp_to_byte` for `token_bytes`.

/// byte -> the code point that spells it in the vocabulary.
pub static BYTE_TO_CP: [u32; 256] = build_byte_to_cp();

/// code point -> the byte it spells (u32::MAX when the code point is not in the alphabet).
pub static CP_TO_BYTE: [u32; 0x144] = build_cp_to_byte();

const fn build_byte_to_cp() -> [u32; 256] {
    let mut bs = [0u32; 512];
    let mut cs = [0u32; 512];
    let mut len = 0usize;
    // The printable set, in the order GPT-2 lists it: 0x21..0x7E, 0xA1..0xAC, 0xAE..0xFF.
    let mut b = 0x21u32;
    while b < 0x7F {
        bs[len] = b;
        cs[len] = b;
        len += 1;
        b += 1;
    }
    let mut b = 0xA1u32;
    while b < 0xAD {
        bs[len] = b;
        cs[len] = b;
        len += 1;
        b += 1;
    }
    let mut b = 0xAEu32;
    while b <= 0xFF {
        bs[len] = b;
        cs[len] = b;
        len += 1;
        b += 1;
    }
    // The remaining 68 bytes, in order, map to 256+n.
    let mut n = 0u32;
    let mut b = 0u32;
    while b < 256 {
        let mut found = false;
        let mut k = 0usize;
        while k < len {
            if bs[k] == b {
                found = true;
                break;
            }
            k += 1;
        }
        if !found {
            bs[len] = b;
            cs[len] = 256 + n;
            n += 1;
            len += 1;
        }
        b += 1;
    }
    let mut t = [0u32; 256];
    let mut i = 0usize;
    while i < len {
        t[bs[i] as usize] = cs[i];
        i += 1;
    }
    t
}

const fn build_cp_to_byte() -> [u32; 0x144] {
    // Invert BYTE_TO_CP: the largest code point in the alphabet is 256+67 = 323 = 0x143.
    let mut t = [u32::MAX; 0x144];
    let table = build_byte_to_cp();
    let mut i = 0u32;
    while i < 256 {
        t[table[i as usize] as usize] = i;
        i += 1;
    }
    t
}

/// Map raw bytes to their vocabulary spelling: every byte becomes one code point's UTF-8.
pub fn map_to_alphabet(piece: &[u8], out: &mut Vec<u8>) {
    out.clear();
    for &b in piece {
        let cp = BYTE_TO_CP[b as usize];
        push_cp_utf8(cp, out);
    }
}

/// The alphabet spelling of one byte, appended as UTF-8.
pub fn push_cp_utf8(cp: u32, out: &mut Vec<u8>) {
    if cp < 0x80 {
        out.push(cp as u8);
    } else if cp < 0x800 {
        out.push(0xC0 | (cp >> 6) as u8);
        out.push(0x80 | (cp & 0x3F) as u8);
    } else if cp < 0x10000 {
        out.push(0xE0 | (cp >> 12) as u8);
        out.push(0x80 | ((cp >> 6) & 0x3F) as u8);
        out.push(0x80 | (cp & 0x3F) as u8);
    } else {
        out.push(0xF0 | (cp >> 18) as u8);
        out.push(0x80 | ((cp >> 12) & 0x3F) as u8);
        out.push(0x80 | ((cp >> 6) & 0x3F) as u8);
        out.push(0x80 | (cp & 0x3F) as u8);
    }
}