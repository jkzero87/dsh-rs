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
                      float* logits);               ///< greedy window of n tokens at pos; row_tokens[i] the pick after
                                                    ///< row i ([n]); logits (may be null) the n_vocab logits after the
                                                    ///< window's last row
    int32_t (*kept)(void*, int32_t slot, int32_t rows);  ///< commits the last window's `rows` kept rows (decode_kept):
                                                    ///< a model that settles its recurrent state per window (Qwen4)
                                                    ///< updates it only here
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
    const char* (*last_error)(void*);               ///< the text of the last error, or null when none
} E5Api;

/// Drives the generation over the api's sessions. Returns 0 when ok; on an error its text goes to stderr and the
/// return is 1. Reads E5_REQUESTS (jsonl: name, input, output), E5_NAMES (comma separated) and E5_OUT; with
/// E5_MODE=resume it runs the resume check of one slot instead.
int32_t e5_main(const E5Api* api);

#ifdef __cplusplus
}
#endif

#endif  // E5_API_H