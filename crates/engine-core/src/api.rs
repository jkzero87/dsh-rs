//! The safe side of the api: the C struct as `repr(C)`, the `Engine` wrapper whose methods return
//! `Result<_, String>`, and `generate`, the greedy driver over one session.

use std::cmp::Ordering;
use std::ffi::{c_char, c_void, CStr};
use std::time::Instant;

/// The C api of native/e5/e5_api.h, `repr(C)` and field for field the same. The function pointers are nullable
/// here so the wrapper can refuse a half-filled api; the layout is the C struct's.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct E5Api {
    /// The C++ side's context; every call takes it as its first argument.
    pub ctx: *mut c_void,
    /// The sessions the engine holds (valid slots: 0 .. n_sessions - 1).
    pub n_sessions: i32,
    /// The model's vocabulary size (the logits buffer's size).
    pub n_vocab: i32,
    /// Rows one decode window holds; a negative answer is an error whose text is in `last_error`.
    pub max_window: Option<unsafe extern "C" fn(*mut c_void, i32) -> i32>,
    /// Takes the memory the session will hold.
    pub prepare: Option<unsafe extern "C" fn(*mut c_void, i32) -> i32>,
    /// Backs `positions` positions of KV.
    pub kv_back: Option<unsafe extern "C" fn(*mut c_void, i32, i64) -> i32>,
    /// Reads n tokens at pos; rows_after positions of the read follow.
    pub prefill: Option<unsafe extern "C" fn(*mut c_void, i32, *const i32, i32, i64, i64, i32) -> i32>,
    /// The prompt is read: workspaces a part kept go back.
    pub end_prompt: Option<unsafe extern "C" fn(*mut c_void, i32) -> i32>,
    /// Greedy window of n tokens at pos; row_tokens[i] the pick after row i, logits (may be null) the n_vocab
    /// logits after the window's last row.
    pub decode: Option<unsafe extern "C" fn(*mut c_void, i32, *const i32, i32, i64, *mut i32, *mut f32) -> i32>,
    /// The text of the last error, or null when none.
    pub last_error: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
}

/// The engine over one E5Api: every method returns `Result<_, String>`, the String the engine's `last_error`
/// left after a call that failed (or a refusal of this side before any call).
pub struct Engine {
    api: E5Api,
}

impl Engine {
    /// Takes the api by value: the struct is plain pointers and function pointers, and the C++ side that owns
    /// the ctx keeps it alive for the whole generation.
    pub fn new(api: E5Api) -> Self {
        Self { api }
    }

    /// The sessions the engine holds.
    pub fn n_sessions(&self) -> i32 {
        self.api.n_sessions
    }

    /// The model's vocabulary size.
    pub fn n_vocab(&self) -> i32 {
        self.api.n_vocab
    }

    /// The text the engine left in `last_error` after a call that failed.
    fn error_text(&self) -> String {
        // SAFETY: last_error is the engine's own call over the ctx its owner keeps alive for the call; the text
        // it returns is borrowed only long enough to copy it into a String.
        unsafe {
            if let Some(last_error) = self.api.last_error {
                let text = last_error(self.api.ctx);
                if !text.is_null() {
                    return CStr::from_ptr(text).to_string_lossy().into_owned();
                }
            }
        }
        "the engine gave no error text".to_string()
    }

    /// The rows one decode window holds on `slot`; a negative answer from the engine is an error.
    pub fn max_window(&self, slot: i32) -> Result<i32, String> {
        let max_window = self
            .api
            .max_window
            .ok_or_else(|| "the engine carries no max_window call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let rows = unsafe { max_window(self.api.ctx, slot) };
        if rows < 0 {
            return Err(self.error_text());
        }
        Ok(rows)
    }

    /// Takes the memory the session of `slot` will hold.
    pub fn prepare(&self, slot: i32) -> Result<(), String> {
        let prepare = self
            .api
            .prepare
            .ok_or_else(|| "the engine carries no prepare call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { prepare(self.api.ctx, slot) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Backs `positions` positions of KV on `slot`.
    pub fn kv_back(&self, slot: i32, positions: i64) -> Result<(), String> {
        let kv_back = self
            .api
            .kv_back
            .ok_or_else(|| "the engine carries no kv_back call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { kv_back(self.api.ctx, slot, positions) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Reads `tokens` at `pos` on `slot`; the read still holds rows_after positions past them, of `total` all.
    pub fn prefill(&self, slot: i32, tokens: &[i32], pos: i64, rows_after: i64, total: i32) -> Result<(), String> {
        if tokens.len() > i32::MAX as usize {
            return Err("prefill: more tokens than i32::MAX".to_string());
        }
        let prefill = self
            .api
            .prefill
            .ok_or_else(|| "the engine carries no prefill call".to_string())?;
        // SAFETY: tokens is a plain &[i32] the engine only reads over this call; the slice's own pointer and
        // length outlive it, and the call checks the slot and catches every C++ exception.
        let code = unsafe {
            prefill(
                self.api.ctx,
                slot,
                tokens.as_ptr(),
                tokens.len() as i32,
                pos,
                rows_after,
                total,
            )
        };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Ends the prompt on `slot`: the workspaces a part kept go back.
    pub fn end_prompt(&self, slot: i32) -> Result<(), String> {
        let end_prompt = self
            .api
            .end_prompt
            .ok_or_else(|| "the engine carries no end_prompt call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { end_prompt(self.api.ctx, slot) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Runs one greedy window of `tokens` at `pos` on `slot`: row_tokens gets the pick after each row (its
    /// length must be the token count), and the logits buffer (when given) the vocabulary's floats after the
    /// window's last row.
    pub fn decode(
        &self,
        slot: i32,
        tokens: &[i32],
        pos: i64,
        row_tokens: &mut [i32],
        logits: Option<&mut [f32]>,
    ) -> Result<(), String> {
        if tokens.len() > i32::MAX as usize {
            return Err("decode: more tokens than i32::MAX".to_string());
        }
        if row_tokens.len() != tokens.len() {
            return Err(format!(
                "decode: row_tokens has {} slots for {} tokens",
                row_tokens.len(),
                tokens.len()
            ));
        }
        if let Some(logits) = logits.as_ref() {
            let vocab = self.api.n_vocab.max(0) as usize;
            if logits.len() < vocab {
                return Err(format!(
                    "decode: the logits buffer holds {} floats, the model's vocabulary is {}",
                    logits.len(),
                    self.api.n_vocab
                ));
            }
        }
        let decode = self
            .api
            .decode
            .ok_or_else(|| "the engine carries no decode call".to_string())?;
        let logits_ptr = match logits {
            Some(logits) => logits.as_mut_ptr(),
            None => std::ptr::null_mut(),
        };
        // SAFETY: tokens is a plain &[i32] the engine only reads over this call; row_tokens and logits are the
        // caller's own buffers, one row pick per token and the vocabulary's floats for the logits, and outlive
        // the call. The call checks the slot and catches every C++ exception.
        let code = unsafe {
            decode(
                self.api.ctx,
                slot,
                tokens.as_ptr(),
                tokens.len() as i32,
                pos,
                row_tokens.as_mut_ptr(),
                logits_ptr,
            )
        };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }
}

/// What one generation produced: the tokens, the top 20 ids of the first pick, and the two phase times in ms.
#[derive(Debug)]
pub struct Generated {
    pub tokens: Vec<i32>,
    pub top20: Vec<i32>,
    pub prompt_ms: f64,
    pub decode_ms: f64,
}

/// The rows one tail window holds when the model's own window allows it.
const TAIL_ROWS: i32 = 5;
/// The slack kv_back takes over the input and the output: positions the generation can still reach.
const KV_SLACK: i64 = 64;

/// Greedy generation on `slot` over `input`: prepare, kv_back of input + max_new + 64, prefill of all but the
/// last five tokens at pos 0 (rows_after 4, total input), one decode window of those five tokens (smaller when
/// the model's window is smaller) with the logits of the first pick, end_prompt, then one-token windows. The
/// picks come from the windows' row_tokens; the top 20 ids come from the first window's logits.
pub fn generate(engine: &Engine, slot: i32, input: &[i32], max_new: usize) -> Result<Generated, String> {
    if input.is_empty() {
        return Err("generate: empty input".to_string());
    }
    if input.len() > i32::MAX as usize {
        return Err("generate: more tokens than i32::MAX".to_string());
    }
    if max_new > i32::MAX as usize {
        return Err("generate: more new tokens than i32::MAX".to_string());
    }

    let start = Instant::now();
    engine.prepare(slot)?;
    let need = input.len() as i64 + max_new as i64 + KV_SLACK;
    engine.kv_back(slot, need)?;
    let rows = engine.max_window(slot)?;
    let window = rows.clamp(1, TAIL_ROWS);
    let tail_from = input.len().saturating_sub(window as usize);
    let tail = &input[tail_from..];
    if tail_from > 0 {
        // The read still holds the tail's rows but the last one, which the window decodes: rows_after.
        engine.prefill(slot, &input[..tail_from], 0, tail.len() as i64 - 1, input.len() as i32)?;
    }
    let want_logits = max_new > 0 && engine.n_vocab() > 0;
    let mut row_tokens = vec![0i32; tail.len()];
    let mut logits = vec![0f32; engine.n_vocab().max(0) as usize];
    engine.decode(
        slot,
        tail,
        tail_from as i64,
        &mut row_tokens,
        if want_logits { Some(&mut logits[..]) } else { None },
    )?;
    engine.end_prompt(slot)?;
    let prompt_ms = start.elapsed().as_secs_f64() * 1000.0;

    let start = Instant::now();
    let mut tokens: Vec<i32> = Vec::with_capacity(max_new);
    let mut top20: Vec<i32> = Vec::new();
    if max_new > 0 {
        // The pick after the window's last row (the last input token) is the first generated token.
        let first = row_tokens[row_tokens.len() - 1];
        tokens.push(first);
        if want_logits {
            top20 = top_k(&logits, 20);
        }
        let mut last = first;
        let mut pos = input.len() as i64;
        let mut one = [0i32; 1];
        while tokens.len() < max_new {
            engine.decode(slot, &[last], pos, &mut one, None)?;
            last = one[0];
            pos += 1;
            tokens.push(last);
        }
    }
    let decode_ms = start.elapsed().as_secs_f64() * 1000.0;
    Ok(Generated {
        tokens,
        top20,
        prompt_ms,
        decode_ms,
    })
}

/// The `k` token ids whose logits are the highest, highest first; ties by id. Fewer than k when the vocabulary
/// is smaller.
fn top_k(logits: &[f32], k: usize) -> Vec<i32> {
    let count = logits.len().min(i32::MAX as usize);
    let mut ids: Vec<i32> = (0..count as i32).collect();
    ids.sort_by(|&a, &b| {
        logits[b as usize]
            .partial_cmp(&logits[a as usize])
            .unwrap_or(Ordering::Equal)
            .then(a.cmp(&b))
    });
    ids.truncate(k);
    ids
}