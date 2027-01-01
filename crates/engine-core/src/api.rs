//! The safe side of the api: the C struct as `repr(C)`, the `Engine` wrapper whose methods return
//! `Result<_, String>`, and `generate`, the greedy driver over one session.

use std::cmp::Ordering;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::AtomicI32;

/// How one decode window samples, `repr(C)` and field for field the C struct of native/e5/e5_api.h. A null
/// `sampling` on decode is greedy, as the calls were before sampling.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct E5Sampling {
    /// The Philox seed of the run; a given seed fixes the reply at any window.
    pub seed: u64,
    /// The absolute draw index of row 0; row i draws counter + i.
    pub counter: u64,
    /// <= 0 means greedy.
    pub temperature: f32,
    /// 1.0 disables the filter.
    pub top_p: f32,
    /// 0 disables; keeps tokens with p >= min_p * p_max.
    pub min_p: f32,
    /// The sampled list's length; 0 (off) keeps every token.
    pub top_k: i32,
    /// 1: the drafts are drawn with rejection sampling (no seed given).
    pub draw_drafts: i32,
    /// 0.
    pub reserved: i32,
}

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
    /// The context the engine holds: the positions one conversation may read up to.
    pub max_context: i64,
    /// Rows one decode window holds; a negative answer is an error whose text is in `last_error`.
    pub max_window: Option<unsafe extern "C" fn(*mut c_void, i32) -> i32>,
    /// Takes the memory the session will hold.
    pub prepare: Option<unsafe extern "C" fn(*mut c_void, i32) -> i32>,
    /// Backs `positions` positions of KV.
    pub kv_back: Option<unsafe extern "C" fn(*mut c_void, i32, i64) -> i32>,
    /// Reads n tokens at pos; rows_after positions of the read follow; more: another part follows, the workspaces
    /// stay; stop (may be null) the read checks atomically at a chunk's end and ends it when it is not 0, which
    /// still returns 0.
    pub prefill:
        Option<unsafe extern "C" fn(*mut c_void, i32, *const i32, i32, i64, i64, i32, i32, *const i32) -> i32>,
    /// The prompt is read: workspaces a part kept go back.
    pub end_prompt: Option<unsafe extern "C" fn(*mut c_void, i32) -> i32>,
    /// The window of n tokens at pos; row_tokens[i] the pick after row i, logits (may be null) the n_vocab
    /// logits after the window's last row. `own_drafts`: the rows after the first are the drafter's own proposal,
    /// in order (the C side's `drawn_drafts`). `sampling` (may be null): how the picks are drawn, null the
    /// greedy path.
    pub decode: Option<
        unsafe extern "C" fn(*mut c_void, i32, *const i32, i32, i64, *mut i32, *mut f32, i32, *const E5Sampling) -> i32,
    >,
    /// Commits the last window's `rows` kept rows (decode_kept): a model that settles its recurrent state per
    /// window (Qwen4) updates it only here.
    pub kept: Option<unsafe extern "C" fn(*mut c_void, i32, i32) -> i32>,
    /// The drafts after `anchor` (the token at `pos`): `draft_begin(anchor, pos, want)` then
    /// `draft_end(ids, chance, cap, n, {})`. A model with no drafter answers `Status::NotImplemented`, which is
    /// not an error and leaves the count at 0.
    pub draft: Option<
        unsafe extern "C" fn(*mut c_void, i32, i32, i64, i32, *mut i32, *mut f32, i32, *mut i32) -> i32,
    >,
    /// The rows the drafter's own next window may hold over its `n` drafts (`own_window(chance, n)`); a negative
    /// answer is an exception whose text is in `last_error`.
    pub own_window: Option<unsafe extern "C" fn(*mut c_void, i32, *const f32, i32) -> i32>,
    /// Gives the pool back the cells past `positions` (0: the conversation left the card).
    pub kv_trim: Option<unsafe extern "C" fn(*mut c_void, i32, i64) -> i32>,
    /// Trims the elastic KV to at least `keep` positions; the return value is dropped.
    pub trim_kv: Option<unsafe extern "C" fn(*mut c_void, i32, i64) -> i32>,
    /// The experts take the room the caches gave back.
    pub kv_room_take: Option<unsafe extern "C" fn(*mut c_void, i32) -> i32>,
    /// The running state's size; a negative answer is an error whose text is in `last_error`.
    pub state_bytes: Option<unsafe extern "C" fn(*mut c_void, i32) -> i64>,
    /// The running state at pos into buf (cap bytes); len gets the bytes it holds; an error when buf is too small.
    pub state_save:
        Option<unsafe extern "C" fn(*mut c_void, i32, i64, *mut u8, i64, *mut i64) -> i32>,
    /// The running state at pos back from buf (len bytes).
    pub state_restore: Option<unsafe extern "C" fn(*mut c_void, i32, i64, *const u8, i64) -> i32>,
    /// Starts one request's Guard over the grammar json (len bytes) with the prompt's n ids ending where generation
    /// starts; 1 with its text when begin refuses the grammar; `on` gets the guard on, 0 without a vocabulary.
    pub grammar_begin: Option<
        unsafe extern "C" fn(*mut c_void, *const c_char, i64, *const i32, i32, *mut i32) -> i32,
    >,
    /// Drops the Guard.
    pub grammar_end: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
    /// Scans the rows' picks from `first`; `miss` gets the first refused row, -1 when all are allowed.
    pub grammar_scan: Option<
        unsafe extern "C" fn(*mut c_void, *const i32, i32, i32, i32, *mut i32) -> i32,
    >,
    /// Redraws `row` under the grammar's mask with an empty bias; `token` the drawn one, `verdict` 0 drawn, 1
    /// fallback, 2 dead; a failed callback is an error with its text.
    pub grammar_redraw: Option<unsafe extern "C" fn(*mut c_void, i32, i32, *mut i32, *mut i32) -> i32>,
    /// Prunes the n drafts in place; `kept` the drafts left.
    pub grammar_refine: Option<unsafe extern "C" fn(*mut c_void, *mut i32, i32, *mut i32) -> i32>,
    /// The model's upkeep before a window on `slot`, with `running` slots about to run (this one among them):
    /// the experts take the VRAM and the expert cache its room back; a refusal is an error with its text.
    pub round_begin: Option<unsafe extern "C" fn(*mut c_void, i32, i32) -> i32>,
    /// Encodes the image of `bytes` (len bytes) on `slot` into the engine's rows: `n_rows` the embedding rows,
    /// `nx` and `ny` the grid across and down, `width` the floats per row; zero rows is an error.
    pub image_encode: Option<
        unsafe extern "C" fn(*mut c_void, i32, *const u8, i64, *mut i32, *mut i32, *mut i32, *mut i32) -> i32,
    >,
    /// Copies the encoded rows into out (cap floats) and frees them; an error when cap is smaller.
    pub image_rows: Option<unsafe extern "C" fn(*mut c_void, *mut f32, i64) -> i32>,
    /// The request's pictures are encoded: the encoder gives its memory back.
    pub images_done: Option<unsafe extern "C" fn(*mut c_void, i32) -> i32>,
    /// Feeds the n_rows embedding rows of width `width` at positions pos.. instead of token embeddings, with
    /// the grid (nx, ny) encode_image gave them.
    pub prefill_image:
        Option<unsafe extern "C" fn(*mut c_void, i32, *const f32, i32, i32, i64, i32, i32) -> i32>,
    /// The text of the last error, or null when none.
    pub last_error: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
    /// Installs (on: 1) or removes (on: 0) the drafter's rows hook: the hook appends the rows every lane 1 commit
    /// normed to the context and keeps the first position; a call whose pos does not continue the last one is an
    /// error (its text comes at the next `capture_rows`).
    pub capture_on: Option<unsafe extern "C" fn(*mut c_void, i32) -> i32>,
    /// Copies the rows out (cap floats at most) and clears them; `pos` the first position kept, `n` the rows,
    /// `width` the floats each row holds.
    pub capture_rows:
        Option<unsafe extern "C" fn(*mut c_void, *mut f32, i64, *mut i64, *mut i32, *mut i32) -> i32>,
    /// How much RAM the cells save at `positions` would take; a negative answer is an error whose text is in
    /// `last_error`.
    pub cells_bytes: Option<unsafe extern "C" fn(*mut c_void, i32, i64) -> i64>,
    /// Copies the cells at `positions` to RAM; the C side keeps them under the fresh `*id` it writes.
    pub cells_save: Option<unsafe extern "C" fn(*mut c_void, i32, i64, *mut i64) -> i32>,
    /// The cells under `id` back onto the card at `positions`.
    pub cells_restore: Option<unsafe extern "C" fn(*mut c_void, i32, i64, i64) -> i32>,
    /// Frees the cells under `id`; an unknown id is ok.
    pub cells_drop: Option<unsafe extern "C" fn(*mut c_void, i64) -> i32>,
    /// The tokens the session holds from now on, position by position: a restored conversation's set_history,
    /// the last call of session_swap.cpp's swap_in, over the last two tokens of the live.
    pub set_history: Option<unsafe extern "C" fn(*mut c_void, i32, *const i32, i64) -> i32>,
    /// The idle engine keeps `mib` MiB of VRAM free on `slot`: below the mark the expert cache shrinks until the
    /// startup reserve is free again; `expert_slots` the cache's slots after the call.
    pub vram_keep: Option<unsafe extern "C" fn(*mut c_void, i32, i64, *mut i64) -> i32>,
    /// Sets or clears the word penalty of `slot`: `list` (`id:value,id:value`) sets it for the draws that follow,
    /// null clears it. A missing call means the engine takes no word penalty.
    pub logit_bias: Option<unsafe extern "C" fn(*mut c_void, i32, *const c_char) -> i32>,
}

/// What `Engine::capture_rows` gave: the rows the drafter's hook collected, their first position and the floats
/// each row holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturedRows {
    /// The first position the rows are at.
    pub pos: i64,
    /// The rows.
    pub n: i32,
    /// The floats each row holds.
    pub width: i32,
}

/// What one image's encoding produced: the embedding rows and the grid encode_image gave them.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageRows {
    /// The embedding rows the image took.
    pub n_rows: i32,
    /// The grid's cells across.
    pub nx: i32,
    /// The grid's cells down.
    pub ny: i32,
    /// The floats each row holds.
    pub width: i32,
    /// The rows themselves: n_rows * width floats.
    pub rows: Vec<f32>,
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

    /// The context the engine holds.
    pub fn max_context(&self) -> i64 {
        self.api.max_context
    }

    /// Whether the engine carries the `logit_bias` call: a missing call means the engine takes no word penalty.
    pub fn has_logit_bias(&self) -> bool {
        self.api.logit_bias.is_some()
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

    /// Reads `tokens` at `pos` on `slot`; the read still holds rows_after positions past them, of `total` the
    /// whole prompt still has to read this part included; `more`: another part follows, the workspaces stay;
    /// `stop` (may be null) the read checks atomically at a chunk's end and ends it when it is not 0, which still
    /// returns ok. The flag is an `AtomicI32` because another thread may set it while the read runs: the pointer
    /// goes to the engine through `AtomicI32::as_ptr`, never through a plain `&i32` reference.
    #[allow(clippy::too_many_arguments)]
    pub fn prefill(
        &self,
        slot: i32,
        tokens: &[i32],
        pos: i64,
        rows_after: i64,
        total: i32,
        more: bool,
        stop: Option<&AtomicI32>,
    ) -> Result<(), String> {
        if tokens.len() > i32::MAX as usize {
            return Err("prefill: more tokens than i32::MAX".to_string());
        }
        let prefill = self
            .api
            .prefill
            .ok_or_else(|| "the engine carries no prefill call".to_string())?;
        let stop_ptr = stop.map_or(std::ptr::null(), |flag| flag.as_ptr());
        // SAFETY: tokens is a plain &[i32] the engine only reads over this call; the slice's own pointer and
        // length outlive it, stop is the caller's own AtomicI32, whose as_ptr gives a *const i32 the engine reads
        // atomically over this call (or null), and the call checks the slot and catches every C++ exception.
        let code = unsafe {
            prefill(
                self.api.ctx,
                slot,
                tokens.as_ptr(),
                tokens.len() as i32,
                pos,
                rows_after,
                total,
                i32::from(more),
                stop_ptr,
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

    /// Runs one window of `tokens` at `pos` on `slot`: row_tokens gets the pick after each row (its
    /// length must be the token count), the logits buffer (when given) the vocabulary's floats after the
    /// window's last row, `own_drafts` tells the engine the rows after the first are the drafter's own
    /// proposal, in order, and `sampling` (None: the greedy path) how the picks are drawn.
    // The argument count follows the C bridge's decode signature, which e5_api.h fixes.
    #[allow(clippy::too_many_arguments)]
    pub fn decode(
        &self,
        slot: i32,
        tokens: &[i32],
        pos: i64,
        row_tokens: &mut [i32],
        logits: Option<&mut [f32]>,
        own_drafts: bool,
        sampling: Option<&E5Sampling>,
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
        // the call; sampling is null or one E5Sampling the caller owns for the call. The call checks the slot
        // and catches every C++ exception.
        let sampling_ptr = sampling.map_or(std::ptr::null(), |s| s as *const E5Sampling);
        let code = unsafe {
            decode(
                self.api.ctx,
                slot,
                tokens.as_ptr(),
                tokens.len() as i32,
                pos,
                row_tokens.as_mut_ptr(),
                logits_ptr,
                i32::from(own_drafts),
                sampling_ptr,
            )
        };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Commits the `rows` the last window on `slot` keeps: the session's recurrent state settles here on the
    /// models that keep it per window (Qwen4), so every window needs this call.
    pub fn decode_kept(&self, slot: i32, rows: i32) -> Result<(), String> {
        let kept = self
            .api
            .kept
            .ok_or_else(|| "the engine carries no kept call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { kept(self.api.ctx, slot, rows) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// The drafts on `slot` after `anchor`, the token at `pos`: `draft_begin(anchor, pos, want)` then
    /// `draft_end(ids, chance, cap, n, {})`. At most `want` proposals, which `ids` and `chance` must hold room
    /// for; returns how many the engine offers. A model with no drafter is not an error: it offers 0.
    pub fn draft(
        &self,
        slot: i32,
        anchor: i32,
        pos: i64,
        want: i32,
        ids: &mut [i32],
        chance: &mut [f32],
    ) -> Result<i32, String> {
        if want < 0 {
            return Err("draft: a negative want".to_string());
        }
        if ids.len() < want as usize || chance.len() < want as usize {
            return Err(format!(
                "draft: {} drafts wanted, the buffers hold {} ids and {} chances",
                want,
                ids.len(),
                chance.len()
            ));
        }
        let draft = self
            .api
            .draft
            .ok_or_else(|| "the engine carries no draft call".to_string())?;
        let cap = ids.len().min(chance.len()) as i32;
        let mut n: i32 = 0;
        // SAFETY: ids and chance are the caller's own buffers, at least `want` long, and the engine writes at
        // most `cap` of them over this call; n is this frame's own. The call checks the slot and catches every
        // C++ exception.
        let code = unsafe {
            draft(
                self.api.ctx,
                slot,
                anchor,
                pos,
                want,
                ids.as_mut_ptr(),
                chance.as_mut_ptr(),
                cap,
                &mut n,
            )
        };
        if code != 0 {
            return Err(self.error_text());
        }
        if n < 0 || n as usize > cap.max(0) as usize {
            return Err(format!(
                "draft: the engine offered {} drafts, the buffers hold {}",
                n, cap
            ));
        }
        Ok(n)
    }

    /// The rows the drafter's own next window on `slot` may hold over its `n` drafts (`own_window(chance, n)`);
    /// the engine's answer, and a negative one is an exception whose text comes back as the error.
    pub fn own_window(&self, slot: i32, chance: &[f32], n: i32) -> Result<i32, String> {
        if n < 0 {
            return Err("own_window: a negative n".to_string());
        }
        let own_window = self
            .api
            .own_window
            .ok_or_else(|| "the engine carries no own_window call".to_string())?;
        // SAFETY: chance is a plain &[f32] the engine only reads over this call; ctx stays alive for the call.
        let rows = unsafe { own_window(self.api.ctx, slot, chance.as_ptr(), n) };
        if rows < 0 {
            return Err(self.error_text());
        }
        Ok(rows)
    }

    /// Gives the pool back the cells past `positions` on `slot` (0: the conversation left the card).
    pub fn kv_trim(&self, slot: i32, positions: i64) -> Result<(), String> {
        let kv_trim = self
            .api
            .kv_trim
            .ok_or_else(|| "the engine carries no kv_trim call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { kv_trim(self.api.ctx, slot, positions) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Trims the elastic KV on `slot` to at least `keep` positions; the engine's return value is dropped.
    pub fn trim_kv(&self, slot: i32, keep: i64) -> Result<(), String> {
        let trim_kv = self
            .api
            .trim_kv
            .ok_or_else(|| "the engine carries no trim_kv call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { trim_kv(self.api.ctx, slot, keep) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// The experts take the room the caches gave back on `slot`.
    pub fn kv_room_take(&self, slot: i32) -> Result<(), String> {
        let kv_room_take = self
            .api
            .kv_room_take
            .ok_or_else(|| "the engine carries no kv_room_take call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { kv_room_take(self.api.ctx, slot) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// The idle engine keeps `mib` MiB of VRAM free on `slot`: below the mark the expert cache shrinks until the
    /// startup reserve is free again. Returns the expert cache's slots after the call.
    pub fn vram_keep(&self, slot: i32, mib: i64) -> Result<i64, String> {
        let vram_keep = self
            .api
            .vram_keep
            .ok_or_else(|| "the engine carries no vram_keep call".to_string())?;
        let mut expert_slots: i64 = 0;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { vram_keep(self.api.ctx, slot, mib, &mut expert_slots) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(expert_slots)
    }

    /// The running state's size on `slot`; a negative answer from the engine is an error.
    pub fn state_bytes(&self, slot: i32) -> Result<i64, String> {
        let state_bytes = self
            .api
            .state_bytes
            .ok_or_else(|| "the engine carries no state_bytes call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let bytes = unsafe { state_bytes(self.api.ctx, slot) };
        if bytes < 0 {
            return Err(self.error_text());
        }
        Ok(bytes)
    }

    /// Saves the running state at `pos` on `slot` into `buf`: an error when the state does not fit. Returns the
    /// bytes the state holds (the slice's own length is the buffer's cap).
    pub fn state_save(&self, slot: i32, pos: i64, buf: &mut [u8]) -> Result<i64, String> {
        if buf.len() > i64::MAX as usize {
            return Err("state_save: more bytes than i64::MAX".to_string());
        }
        let state_save = self
            .api
            .state_save
            .ok_or_else(|| "the engine carries no state_save call".to_string())?;
        let mut len: i64 = 0;
        // SAFETY: buf is the caller's own buffer, the engine writes it over this call only; the call checks the
        // slot and catches every C++ exception, and len is this frame's own.
        let code = unsafe {
            state_save(
                self.api.ctx,
                slot,
                pos,
                buf.as_mut_ptr(),
                buf.len() as i64,
                &mut len,
            )
        };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(len)
    }

    /// Restores the running state at `pos` on `slot` from `buf`: an error when the state's size is not len.
    pub fn state_restore(&self, slot: i32, pos: i64, buf: &[u8]) -> Result<(), String> {
        if buf.len() > i64::MAX as usize {
            return Err("state_restore: more bytes than i64::MAX".to_string());
        }
        let state_restore = self
            .api
            .state_restore
            .ok_or_else(|| "the engine carries no state_restore call".to_string())?;
        // SAFETY: buf is a plain &[u8] the engine only reads over this call; the call checks the slot and catches
        // every C++ exception.
        let code = unsafe { state_restore(self.api.ctx, slot, pos, buf.as_ptr(), buf.len() as i64) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// How much RAM the cells save at `positions` on `slot` would take; a negative answer from the engine is an
    /// error.
    pub fn cells_bytes(&self, slot: i32, positions: i64) -> Result<i64, String> {
        let cells_bytes = self
            .api
            .cells_bytes
            .ok_or_else(|| "the engine carries no cells_bytes call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let bytes = unsafe { cells_bytes(self.api.ctx, slot, positions) };
        if bytes < 0 {
            return Err(self.error_text());
        }
        Ok(bytes)
    }

    /// Copies the cells at `positions` on `slot` to RAM; the engine keeps them under the id it answers with.
    pub fn cells_save(&self, slot: i32, positions: i64) -> Result<i64, String> {
        let cells_save = self
            .api
            .cells_save
            .ok_or_else(|| "the engine carries no cells_save call".to_string())?;
        let mut id: i64 = 0;
        // SAFETY: id is this frame's own; the call checks the slot and catches every C++ exception.
        let code = unsafe { cells_save(self.api.ctx, slot, positions, &mut id) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(id)
    }

    /// Puts the cells under `id` back onto the card at `positions` on `slot`.
    pub fn cells_restore(&self, slot: i32, id: i64, positions: i64) -> Result<(), String> {
        let cells_restore = self
            .api
            .cells_restore
            .ok_or_else(|| "the engine carries no cells_restore call".to_string())?;
        // SAFETY: the call checks the slot and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { cells_restore(self.api.ctx, slot, id, positions) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Frees the cells under `id`; an unknown id is ok.
    pub fn cells_drop(&self, id: i64) -> Result<(), String> {
        let cells_drop = self
            .api
            .cells_drop
            .ok_or_else(|| "the engine carries no cells_drop call".to_string())?;
        // SAFETY: the call only reads the ctx's own map; ctx stays alive for the call.
        let code = unsafe { cells_drop(self.api.ctx, id) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// The tokens the session holds from now on on `slot`, position by position: the last two of a restored
    /// conversation's live, the last call of session_swap.cpp's swap_in.
    pub fn set_history(&self, slot: i32, tokens: &[i32]) -> Result<(), String> {
        let set_history = self
            .api
            .set_history
            .ok_or_else(|| "the engine carries no set_history call".to_string())?;
        // SAFETY: the call reads the caller's own slice of tokens; an empty slice reads nothing.
        let code = unsafe { set_history(self.api.ctx, slot, tokens.as_ptr(), tokens.len() as i64) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Starts the request's Guard over the grammar json: `json` the grammar object's bytes, `prompt` the ids that
    /// end where generation starts. Returns whether the Guard is on (a start without a vocabulary answers off);
    /// a grammar `begin` refuses is an error with its text.
    pub fn grammar_begin(&self, json: &[u8], prompt: &[i32]) -> Result<bool, String> {
        if json.len() > i64::MAX as usize {
            return Err("grammar_begin: more bytes than i64::MAX".to_string());
        }
        if prompt.len() > i32::MAX as usize {
            return Err("grammar_begin: more prompt ids than i32::MAX".to_string());
        }
        let grammar_begin = self
            .api
            .grammar_begin
            .ok_or_else(|| "the engine carries no grammar_begin call".to_string())?;
        let mut on: i32 = 0;
        // SAFETY: json and prompt are plain buffers the engine only reads over this call, on is this frame's own,
        // and the call catches every C++ exception.
        let code = unsafe {
            grammar_begin(
                self.api.ctx,
                json.as_ptr() as *const c_char,
                json.len() as i64,
                prompt.as_ptr(),
                prompt.len() as i32,
                &mut on,
            )
        };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(on != 0)
    }

    /// Drops the Guard.
    pub fn grammar_end(&self) -> Result<(), String> {
        let grammar_end = self
            .api
            .grammar_end
            .ok_or_else(|| "the engine carries no grammar_end call".to_string())?;
        // SAFETY: the call catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { grammar_end(self.api.ctx) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Scans the window's `rows` picks from `first` (`count_window` counts the window): the first refused pick,
    /// -1 when all are allowed.
    pub fn grammar_scan(&self, picks: &[i32], rows: i32, first: i32, count_window: bool) -> Result<i32, String> {
        if rows < 0 || first < 0 || first > rows || picks.len() < rows as usize {
            return Err("grammar_scan: a bad row count or buffer".to_string());
        }
        let grammar_scan = self
            .api
            .grammar_scan
            .ok_or_else(|| "the engine carries no grammar_scan call".to_string())?;
        let mut miss: i32 = 0;
        // SAFETY: picks is a plain i32 slice the engine only reads over this call and miss is this frame's own.
        let code =
            unsafe { grammar_scan(self.api.ctx, picks.as_ptr(), rows, first, i32::from(count_window), &mut miss) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(miss)
    }

    /// Redraws `row` under the grammar's mask with an empty bias: the drawn token and the verdict, 0 drawn, 1
    /// fallback, 2 dead.
    pub fn grammar_redraw(&self, slot: i32, row: i32) -> Result<(i32, i32), String> {
        let grammar_redraw = self
            .api
            .grammar_redraw
            .ok_or_else(|| "the engine carries no grammar_redraw call".to_string())?;
        let mut token: i32 = 0;
        let mut verdict: i32 = 0;
        // SAFETY: token and verdict are this frame's own; the call checks the slot and catches every C++ exception.
        let code = unsafe { grammar_redraw(self.api.ctx, slot, row, &mut token, &mut verdict) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok((token, verdict))
    }

    /// Prunes `drafts` in place: the drafts the grammar keeps.
    pub fn grammar_refine(&self, drafts: &mut [i32]) -> Result<i32, String> {
        if drafts.len() > i32::MAX as usize {
            return Err("grammar_refine: more drafts than i32::MAX".to_string());
        }
        let grammar_refine = self
            .api
            .grammar_refine
            .ok_or_else(|| "the engine carries no grammar_refine call".to_string())?;
        let mut kept: i32 = 0;
        // SAFETY: drafts is the caller's own buffer, which the engine prunes in place over this call only, and kept
        // is this frame's own.
        let code =
            unsafe { grammar_refine(self.api.ctx, drafts.as_mut_ptr(), drafts.len() as i32, &mut kept) };
        if code != 0 {
            return Err(self.error_text());
        }
        if kept < 0 || kept as usize > drafts.len() {
            return Err(format!(
                "grammar_refine: the engine kept {} drafts, the buffer holds {}",
                kept,
                drafts.len()
            ));
        }
        Ok(kept)
    }

    /// The model's upkeep before a window on `slot`, with `running` slots about to run (this one among them):
    /// the experts take the VRAM and the expert cache its room back; a refusal is an error with its text.
    pub fn round_begin(&self, slot: i32, running: i32) -> Result<(), String> {
        let round_begin = self
            .api
            .round_begin
            .ok_or_else(|| "the engine carries no round_begin call".to_string())?;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { round_begin(self.api.ctx, slot, running) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Encodes the image of `bytes` on `slot`: image_encode writes the rows into the engine, image_rows copies
    /// them out, and images_done runs always, also after an error - the first error is the one returned.
    pub fn encode_image(&self, slot: i32, bytes: &[u8]) -> Result<ImageRows, String> {
        let image_encode = self
            .api
            .image_encode
            .ok_or_else(|| "the engine carries no image_encode call".to_string())?;
        let image_rows = self
            .api
            .image_rows
            .ok_or_else(|| "the engine carries no image_rows call".to_string())?;
        let images_done = self
            .api
            .images_done
            .ok_or_else(|| "the engine carries no images_done call".to_string())?;
        if bytes.len() > i64::MAX as usize {
            return Err("encode_image: more bytes than i64::MAX".to_string());
        }
        let mut n_rows: i32 = 0;
        let mut nx: i32 = 0;
        let mut ny: i32 = 0;
        let mut width: i32 = 0;
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call,
        // bytes is the caller's own slice for the call only, and the four counts are this frame's own.
        let code = unsafe {
            image_encode(
                self.api.ctx,
                slot,
                bytes.as_ptr(),
                bytes.len() as i64,
                &mut n_rows,
                &mut nx,
                &mut ny,
                &mut width,
            )
        };
        let mut rows: Option<ImageRows> = None;
        let mut first_error: Option<String> = None;
        if code != 0 {
            first_error = Some(self.error_text());
        } else if n_rows <= 0 || width < 0 {
            first_error = Some(format!(
                "image_encode: the engine gave {} rows of width {}",
                n_rows, width
            ));
        } else {
            let cap = n_rows as i64 * width as i64;
            let mut buffer = vec![0.0f32; cap as usize];
            // SAFETY: buffer is this frame's own buffer of cap floats; the engine copies the rows into it for
            // this call only.
            let code = unsafe { image_rows(self.api.ctx, buffer.as_mut_ptr(), cap) };
            if code != 0 {
                first_error = Some(self.error_text());
            } else {
                rows = Some(ImageRows {
                    n_rows,
                    nx,
                    ny,
                    width,
                    rows: buffer,
                });
            }
        }
        // images_done runs always, also after an error: the encoder gives its memory back.
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call.
        if unsafe { images_done(self.api.ctx, slot) } != 0 && first_error.is_none() {
            first_error = Some(self.error_text());
        }
        match (first_error, rows) {
            (Some(error), _) => Err(error),
            (None, Some(rows)) => Ok(rows),
            (None, None) => Err("the engine left no rows".to_string()),
        }
    }

    /// Feeds the image's rows at positions pos.. instead of token embeddings, with the grid encode_image gave
    /// them.
    pub fn prefill_image(&self, slot: i32, rows: &ImageRows, pos: i64) -> Result<(), String> {
        let prefill_image = self
            .api
            .prefill_image
            .ok_or_else(|| "the engine carries no prefill_image call".to_string())?;
        if rows.rows.len() as i64 != rows.n_rows as i64 * rows.width as i64 {
            return Err(format!(
                "prefill_image: the rows hold {} floats, n_rows * width is {}",
                rows.rows.len(),
                rows.n_rows as i64 * rows.width as i64
            ));
        }
        // SAFETY: the call checks the slot itself and catches every C++ exception; ctx stays alive for the call,
        // and the rows are the caller's own buffer the engine reads for this call only.
        let code = unsafe {
            prefill_image(
                self.api.ctx,
                slot,
                rows.rows.as_ptr(),
                rows.n_rows,
                rows.width,
                pos,
                rows.nx,
                rows.ny,
            )
        };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Installs (`true`) or removes (`false`) the drafter's rows hook; the hook appends the rows every lane 1
    /// commit normed to the context and keeps the first position.
    pub fn capture_on(&self, on: bool) -> Result<(), String> {
        let capture_on = self
            .api
            .capture_on
            .ok_or_else(|| "the engine carries no capture_on call".to_string())?;
        // SAFETY: the call catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { capture_on(self.api.ctx, i32::from(on)) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(())
    }

    /// Copies the rows the drafter's hook collected out of `out` (cap floats at most) and clears them: the first
    /// position kept, the rows and the floats each row holds.
    pub fn capture_rows(&self, out: &mut [f32]) -> Result<CapturedRows, String> {
        let capture_rows = self
            .api
            .capture_rows
            .ok_or_else(|| "the engine carries no capture_rows call".to_string())?;
        let mut pos: i64 = 0;
        let mut n: i32 = 0;
        let mut width: i32 = 0;
        // SAFETY: out is the caller's buffer the call fills with at most out.len() floats; the three outputs are
        // this call's own locals; the call catches every C++ exception and ctx stays alive for the call.
        let code =
            unsafe { capture_rows(self.api.ctx, out.as_mut_ptr(), out.len() as i64, &mut pos, &mut n, &mut width) };
        if code != 0 {
            return Err(self.error_text());
        }
        Ok(CapturedRows { pos, n, width })
    }

    /// Sets (`Some(list)`, `id:value,id:value`) or clears (`None`) the word penalty of `slot`: the penalty adds to
    /// the logits of the draws that follow on the session, the grammar redraws included. A missing call is the
    /// error text; the engine's own refusal (a list outside its rules) comes from its `last_error`.
    pub fn set_word_bias(&self, slot: i32, list: Option<&str>) -> Result<(), String> {
        let logit_bias = self
            .api
            .logit_bias
            .ok_or_else(|| "the engine carries no logit_bias call".to_string())?;
        // The C side takes the list as a NUL-terminated string: the caller's &str is copied into one, and the
        // copy outlives the call.
        let owned;
        let list_ptr = match list {
            Some(text) => {
                owned = std::ffi::CString::new(text)
                    .map_err(|_| "logit_bias: the list carries a NUL byte".to_string())?;
                owned.as_ptr()
            }
            None => std::ptr::null(),
        };
        // SAFETY: list is null or the caller's own NUL-terminated copy, which the call only reads over this call;
        // the call checks the slot and catches every C++ exception; ctx stays alive for the call.
        let code = unsafe { logit_bias(self.api.ctx, slot, list_ptr) };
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

/// Greedy generation on `slot` over `input` in one go: a new conversation runs `input` with no stops and closes,
/// so the calls are exactly the ones `Conversation::run` and `close` make (the same order Basalt's scheduler runs
/// one request in: max_window, then kv_back of n + w, trim_kv of n + 4096, kv_trim of n + w and kv_room_take;
/// prefill of all but the last token at pos 0 (rows_after 0, total n - 1, more 0); end_prompt; then the decode
/// windows, each preceded by kv_back of pos + T - every window but the run's first, also by round_begin of 1 -
/// and followed by kept, plus the next window's draft after every kept but the last one when the model's window
/// holds more than one row; and kv_trim(0) at close).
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
    let mut conversation = crate::conversation::Conversation::new(slot);
    let options = crate::conversation::RunOptions {
        stops: &[],
        images: &[],
        max_new,
        eos: &[],
        cancel: None,
        top20: true,
        drafts: true,
        grammar: false,
        sampling: None,
        log_windows: false,
    };
    let run = conversation.run(engine, input, options, &mut |_event: crate::conversation::Event| {})?;
    conversation.close(engine)?;
    Ok(Generated {
        tokens: run.tokens,
        top20: run.top20,
        prompt_ms: run.prompt_ms,
        decode_ms: run.decode_ms,
    })
}

/// The `k` token ids whose logits are the highest, highest first; ties by id. Fewer than k when the vocabulary
/// is smaller.
pub(crate) fn top_k(logits: &[f32], k: usize) -> Vec<i32> {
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