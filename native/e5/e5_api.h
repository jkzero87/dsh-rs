// native/e5/e5_api.h - the plain-C seam between Basalt's loaded model and Rust's driver.
//
// Basalt loads the model, fills one E5Api from its started sessions and calls e5_main(&api). Rust drives the
// generation through the api's calls and returns. Every call returns 0 when ok and 1 on an error, whose text is
// then in last_error(ctx) until the next call. Two calls answer with a value: max_window returns the rows a decode
// window holds (at least 1), and state_bytes the running state's size; a negative return is an error whose text
// is in last_error.
// The C++ side (native/e5/shim.cpp) fills this struct and implements the calls over ModelSession; the Rust side
// (crates/engine-core) declares the same struct repr(C) and wraps it in a safe Engine.
#ifndef E5_API_H
#define E5_API_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// How one decode window samples: the seed and the absolute draw index of its first row, the sampler's shape and
/// whether the drafts are drawn with rejection sampling. `reserved` stays 0. A null `sampling` on decode is
/// greedy, as today.
typedef struct E5Sampling {
    uint64_t seed;                                      ///< the Philox seed of the run; a given seed fixes the reply
    uint64_t counter;                                   ///< the absolute draw index of row 0; row i draws counter + i
    float temperature;                                  ///< <= 0 means greedy
    float top_p;                                        ///< 1.0 disables the filter
    float min_p;                                        ///< 0 disables; keeps tokens with p >= min_p * p_max
    int32_t top_k;                                      ///< the sampled list's length; 0 (off) keeps every token
    int32_t draw_drafts;                                ///< 1: the drafts are drawn with rejection sampling (no seed)
    int32_t reserved;                                   ///< 0
} E5Sampling;

/// One engine: the C++ context, the model's shape, and the calls Rust makes on Basalt's sessions.
typedef struct E5Api {
    void* ctx;                                      ///< the C++ side's context; every call takes it as its first argument
    int32_t n_sessions;                             ///< the sessions the engine holds (valid slots: 0 .. n_sessions - 1)
    int32_t n_vocab;                                ///< the model's vocabulary size (the logits buffer's size)
    int64_t max_context;                             ///< the context the engine holds: the positions one conversation may read up to
    int32_t (*max_window)(void*, int32_t slot);     ///< rows one decode window holds; negative: error (last_error)
    int32_t (*prepare)(void*, int32_t slot);        ///< takes the memory the session will hold
    int32_t (*kv_back)(void*, int32_t slot, int64_t positions);   ///< backs `positions` positions of KV
    int32_t (*prefill)(void*, int32_t slot, const int32_t* tokens, int32_t n, int64_t pos, int64_t rows_after,
                       int32_t total, int32_t more, const int32_t* stop); ///< reads n tokens at pos; rows_after
                                                     ///< positions of the read follow; more: another part follows,
                                                     ///< the workspaces stay; stop (may be null) the read checks
                                                     ///< atomically at a chunk's end and ends the read when it is
                                                     ///< not 0, which still returns 0: a stopped read cannot be told
                                                     ///< from a complete one
    int32_t (*end_prompt)(void*, int32_t slot);     ///< the prompt is read: workspaces a part kept go back
    int32_t (*decode)(void*, int32_t slot, const int32_t* tokens, int32_t n, int64_t pos, int32_t* row_tokens,
                      float* logits, int32_t own_drafts, const E5Sampling* sampling); ///< window of n tokens at pos;
                                                    ///< row_tokens[i] the pick after row i ([n]); logits (may be null)
                                                    ///< the n_vocab logits after the window's last row; own_drafts:
                                                    ///< the rows after the first are the drafter's own proposal, in
                                                    ///< order (drawn_drafts); sampling (may be null) how the picks
                                                    ///< are drawn, null the greedy path
    int32_t (*kept)(void*, int32_t slot, int32_t rows);  ///< commits the last window's `rows` kept rows (decode_kept):
                                                    ///< a model that settles its recurrent state per window (Qwen4)
                                                    ///< updates it only here
    int32_t (*draft)(void*, int32_t slot, int32_t anchor, int64_t pos, int32_t want, int32_t* ids, float* chance,
                     int32_t cap, int32_t* n);        ///< draft_begin(anchor, pos, want) then draft_end(ids, chance,
                                                    ///< cap, n, {}): at most cap drafts after the anchor (the token at
                                                    ///< pos), *n the count; Status::NotImplemented from either is not
                                                    ///< an error and leaves *n = 0
    int32_t (*own_window)(void*, int32_t slot, const float* chance, int32_t n); ///< own_window(chance, n): the rows the
                                                    ///< drafter's own next window may hold over its n drafts; -1 on
                                                    ///< an exception
    int32_t (*kv_trim)(void*, int32_t slot, int64_t positions);  ///< gives the pool back the cells past `positions`
                                                    ///< (0: the conversation left the card)
    int32_t (*trim_kv)(void*, int32_t slot, int64_t keep);       ///< trims the elastic KV to at least `keep`
                                                    ///< positions; the return value is dropped
    int32_t (*kv_room_take)(void*, int32_t slot);                ///< the experts take the room the caches gave back
    int64_t (*state_bytes)(void*, int32_t slot);                 ///< the running state's size; negative: error (last_error)
    int32_t (*state_save)(void*, int32_t slot, int64_t pos, uint8_t* buf, int64_t cap, int64_t* len);
                                                                 ///< the running state at pos into buf (cap bytes);
                                                                 ///< *len the bytes it holds; error when buf is too small
    int32_t (*state_restore)(void*, int32_t slot, int64_t pos, const uint8_t* buf, int64_t len);
                                                                 ///< the running state at pos back from buf (len bytes)
    int32_t (*grammar_begin)(void*, const char* json, int64_t len, const int32_t* prompt, int32_t n, int32_t* on);
                                                                 ///< starts one request's Guard over the grammar json
                                                                 ///< (len bytes) with the prompt's n ids ending where
                                                                 ///< generation starts; 1 with its text when begin
                                                                 ///< refuses the grammar; *on the guard on, 0 without
                                                                 ///< a vocabulary
    int32_t (*grammar_end)(void*);                    ///< drops the Guard
    int32_t (*grammar_scan)(void*, const int32_t* picks, int32_t rows, int32_t first, int32_t count_window,
                             int32_t* miss);          ///< scans the rows' picks from `first`; *miss the first refused
                                                    ///< row, -1 when all are allowed
    int32_t (*grammar_redraw)(void*, int32_t slot, int32_t row, int32_t* token, int32_t* verdict);
                                                                 ///< redraws `row` under the grammar's mask with an
                                                                 ///< empty bias (resample_row(row, allow_mask, nullptr,
                                                                 ///< t) and copy_logits(row)); *token the drawn one,
                                                                 ///< *verdict 0 drawn, 1 fallback, 2 dead; a failed
                                                                 ///< callback is an error with its text
    int32_t (*grammar_refine)(void*, int32_t* drafts, int32_t n, int32_t* kept);
                                                                 ///< prunes the n drafts in place (refine_drafts
                                                                 ///< pruning only); *kept the drafts left
    int32_t (*round_begin)(void*, int32_t slot, int32_t running); ///< the model's upkeep before a window, with
                                                     ///< `running` slots about to run (this one among them): the
                                                     ///< experts take the VRAM and the expert cache its room back;
                                                     ///< a refusal is an error with its text
    int32_t (*image_encode)(void*, int32_t slot, const uint8_t* bytes, int64_t len, int32_t* n_rows, int32_t* nx,
                            int32_t* ny, int32_t* width);        ///< encodes the image of `bytes` (len bytes) on
                                                     ///< `slot` into the engine's rows: *n_rows the embedding
                                                     ///< rows, *nx and *ny the grid across and down, *width the
                                                     ///< floats per row; zero rows is an error
    int32_t (*image_rows)(void*, float* out, int64_t cap);      ///< copies the encoded rows into out (cap floats)
                                                     ///< and frees them; an error when cap is smaller
    int32_t (*images_done)(void*, int32_t slot);                ///< the request's pictures are encoded: the
                                                     ///< encoder gives its memory back
    int32_t (*prefill_image)(void*, int32_t slot, const float* rows, int32_t n_rows, int32_t width, int64_t pos,
                             int32_t nx, int32_t ny);           ///< feeds the n_rows embedding rows of width
                                                     ///< `width` at positions pos.. instead of token embeddings,
                                                     ///< with the grid (nx, ny) encode_image gave them
    const char* (*last_error)(void*);               ///< the text of the last error, or null when none
    int32_t (*capture_on)(void*, int32_t on);        ///< installs (on: 1) or removes (on: 0) the drafter's rows
                                                     ///< hook: the hook appends the rows every lane 1 commit
                                                     ///< normed to the context and keeps the first position; a
                                                     ///< call whose pos does not continue the last one is an
                                                     ///< error (last_error at the next capture_rows)
    int32_t (*capture_rows)(void*, float* out, int64_t cap, int64_t* pos, int32_t* n, int32_t* width);
                                                     ///< copies the rows out (cap floats at most) and clears
                                                     ///< them; *pos the first position kept, *n the rows, *width
                                                     ///< the floats each row holds
    int64_t (*cells_bytes)(void*, int32_t slot, int64_t positions);
                                                     ///< how much RAM the cells save at `positions` would take;
                                                     ///< negative: error (last_error)
    int32_t (*cells_save)(void*, int32_t slot, int64_t positions, int64_t* id);
                                                     ///< copies the cells at `positions` to RAM; the C side keeps
                                                     ///< them under the fresh `*id` it writes
    int32_t (*cells_restore)(void*, int32_t slot, int64_t id, int64_t positions);
                                                     ///< the cells under `id` back onto the card at `positions`
    int32_t (*cells_drop)(void*, int64_t id);        ///< frees the cells under `id`; unknown id: ok
    int32_t (*set_history)(void*, int32_t slot, const int32_t* tokens, int64_t n);
                                                     ///< the tokens the session holds from now on, position by
                                                     ///< position: a restored conversation's set_history, the
                                                     ///< last call of session_swap.cpp's swap_in
    int32_t (*vram_keep)(void*, int32_t slot, int64_t mib, int64_t* expert_slots);
                                                     ///< the idle engine keeps `mib` MiB of VRAM free on `slot`:
                                                     ///< below the mark the expert cache shrinks until the
                                                     ///< startup reserve is free again; *expert_slots the cache's
                                                     ///< slots after the call
    int32_t (*logit_bias)(void*, int32_t slot, const char* list);
    ///< sets or clears the word penalty of `slot`: `list` (`id:value,id:value`) sets it for the draws that
    ///< follow, null clears it; a missing call means the engine takes no word penalty
} E5Api;

/// Drives the generation over the api's sessions. Returns 0 when ok; on an error its text goes to stderr and the
/// return is 1. Reads E5_REQUESTS (jsonl: name, input, output), E5_NAMES (comma separated) and E5_OUT; with
/// E5_MODE=resume it runs the resume check of one slot instead.
int32_t e5_main(const E5Api* api);

#ifdef __cplusplus
}
#endif

#endif  // E5_API_H