// native/e5/shim.cpp - Basalt's run_session over the bridge: it fills one E5Api from the started model and its
// sessions and hands it to Rust's e5_main. Every call checks the slot, maps onto one ModelSession call (the order
// and the fields follow adapter_prompt in src/program/generate/adapter.cpp) and catches every C++ exception, so
// nothing unwinds into Rust.
#include "e5_api.h"

#include "basalt/core/checkpoint_transfer.hpp"
#include "basalt/core/conversation_cache.hpp"
#include "basalt/core/logit_bias.hpp"
#include "basalt/core/model_file.hpp"
#include "basalt/kernels/sampler.hpp"
#include "basalt/model/adapter.hpp"
#include "basalt/models/qwen4exp/decode/dflash2.hpp"
#include "basalt/program/grammar/guard.hpp"
#include "basalt/program/options.hpp"

#include <array>
#include <cstdio>
#include <cstring>
#include <exception>
#include <map>
#include <memory>
#include <optional>
#include <string>
#include <utility>
#include <vector>

namespace {

/// What the api's ctx points at: the started model with its sessions, the text of the last error, the vocabulary the
/// grammar walks (built once at start when --grammar is on), the request's Guard (grammar_begin makes one), the
/// rows the last encode_image left (image_encode fills them, image_rows copies them out and frees them), the draft
/// model's rows the drafter's hook appends (capture_on installs the hook, capture_rows copies them out) and the
/// parked conversations' cells (cells_save holds them under an id until cells_restore or cells_drop frees them).
struct ShimCtx {
    basalt::model::Started* started = nullptr;
    std::string error;
    std::optional<basalt::program::grammar::PackVocab> vocab;
    std::unique_ptr<basalt::program::grammar::Guard> guard;
    std::vector<float> image_rows;
    // The word penalty of the last set call: the parsed bias, kept here because the upload to the card is
    // asynchronous on the sampling stream (Basalt's own loop keeps req_bias for the whole request the same
    // way). The next set or the clear replaces it.
    std::vector<float> logit_bias;
    // capture mode: the hook is installed, the rows appended so far, the first position kept, the floats each row
    // holds and the hook's own error (a call whose pos does not continue the last one)
    bool capture = false;
    std::vector<float> capture_rows;
    int64_t capture_pos = 0;
    int capture_width = 0;
    std::string capture_error;
    // The parked conversations: the cells each save left in RAM under its id. set_history comes from the Rust
    // side after state_restore, the order of session_swap.cpp's swap_in. The map dies with the ctx, so every
    // cell still held is freed when the engine ends.
    std::map<int64_t, std::vector<basalt::core::ConversationKv>> cells;
    int64_t next_cells_id = 1;
};

/// The session of `slot`, or null with the error text set when the slot is out of range.
basalt::model::ModelSession* session_at(ShimCtx& ctx, int32_t slot) {
    const size_t n = ctx.started->sessions.size();
    if (slot < 0 || static_cast<size_t>(slot) >= n) {
        ctx.error = "slot " + std::to_string(slot) + " is out of range (" + std::to_string(n) + " sessions)";
        return nullptr;
    }
    return ctx.started->sessions[static_cast<size_t>(slot)].get();
}

/// Runs `body` on the slot's session: the slot check, the call and every exception end in 0 or 1 with the text in
/// ctx.error. A Refused or Error result is an error like any other; its message is the text.
template <typename Body>
int32_t on_session(ShimCtx& ctx, int32_t slot, Body body) {
    ctx.error.clear();
    try {
        if (basalt::model::ModelSession* s = session_at(ctx, slot)) {
            const basalt::model::Result r = body(*s);
            if (!r.ok()) {
                ctx.error = r.message.empty() ? "the session refused the call" : r.message;
                return 1;
            }
            return 0;
        }
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return 1;
}

int32_t shim_max_window(void* vctx, int32_t slot) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    try {
        if (basalt::model::ModelSession* s = session_at(ctx, slot)) return s->max_window();
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return -1;  // a negative answer is the error; its text is in last_error
}

int32_t shim_prepare(void* vctx, int32_t slot) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return on_session(ctx, slot, [](basalt::model::ModelSession& s) { return s.prepare(); });
}

int32_t shim_round_begin(void* vctx, int32_t slot, int32_t running) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return on_session(ctx, slot, [running](basalt::model::ModelSession& s) { return s.round_begin(running); });
}

int32_t shim_kv_back(void* vctx, int32_t slot, int64_t positions) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return on_session(ctx, slot, [positions](basalt::model::ModelSession& s) { return s.kv_back(positions); });
}

int32_t shim_prefill(void* vctx, int32_t slot, const int32_t* tokens, int32_t n, int64_t pos, int64_t rows_after,
                     int32_t total, int32_t more, const int32_t* stop) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    if (n < 0 || (n > 0 && tokens == nullptr)) {
        ctx.error.clear();
        ctx.error = "prefill: null tokens";
        return 1;
    }
    const int32_t code = on_session(ctx, slot, [tokens, n, pos, rows_after, total, more, stop](
                                                   basalt::model::ModelSession& s) {
        basalt::model::PrefillRequest pr;
        pr.tokens = tokens;
        pr.n_tokens = n;
        pr.pos = pos;
        pr.rows_after = rows_after;
        pr.total_tokens = total;
        pr.more = more != 0;  // another part follows: the workspaces stay until end_prompt()
        if (stop != nullptr) {
            // The read checks this at a chunk's end and ends it when it is not 0. Basalt may call it from another
            // thread, so the load is atomic; a stopped read still returns ok, so this cannot tell a stopped read
            // from a complete one.
            pr.stop = [stop]() -> bool { return __atomic_load_n(stop, __ATOMIC_ACQUIRE) != 0; };
        }
        return s.prefill_chunk(pr);
    });
    return code;
}

int32_t shim_end_prompt(void* vctx, int32_t slot) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    try {
        if (basalt::model::ModelSession* s = session_at(ctx, slot)) s->end_prompt();
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return ctx.error.empty() ? 0 : 1;
}

int32_t shim_decode(void* vctx, int32_t slot, const int32_t* tokens, int32_t n, int64_t pos, int32_t* row_tokens,
                    float* logits, int32_t own_drafts, const E5Sampling* sampling) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    if (n < 0 || (n > 0 && (tokens == nullptr || row_tokens == nullptr))) {
        ctx.error.clear();
        ctx.error = "decode: null tokens or row_tokens";
        return 1;
    }
    const int32_t code = on_session(ctx, slot, [tokens, n, pos, row_tokens, logits, own_drafts, sampling](
                                                   basalt::model::ModelSession& s) {
        basalt::model::DecodeRequest dr;
        dr.tokens = tokens;
        dr.n_tokens = n;
        dr.pos = pos;
        if (n == 1) {
            dr.next_token = row_tokens;  // the greedy pick after the one row; row_tokens stays null
        } else {
            dr.row_tokens = row_tokens;  // the pick after every row
        }
        dr.logits = logits;     // null: the caller asks for no logits
        // The sampling params live on this frame: decode_window runs inside on_session, so they outlive it.
        basalt::kernels::SamplerParams params;
        if (sampling != nullptr) {
            params.seed = sampling->seed;
            params.counter = sampling->counter;
            params.temperature = sampling->temperature;
            params.top_p = sampling->top_p;
            params.min_p = sampling->min_p;
            params.top_k = sampling->top_k;
            params.greedy = sampling->temperature <= 0.0f;
            params.draw_drafts = sampling->draw_drafts != 0;
            dr.sampling = &params;
        } else {
            dr.sampling = nullptr;  // greedy: no sampling
        }
        dr.drawn_drafts = own_drafts != 0;  // the rows after the first are the drafter's own proposal
        return s.decode_window(dr);
    });
    return code;
}

int32_t shim_draft(void* vctx, int32_t slot, int32_t anchor, int64_t pos, int32_t want, int32_t* ids, float* chance,
                   int32_t cap, int32_t* n) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    if (n == nullptr || want < 0 || cap < 0 || (want > 0 && (ids == nullptr || chance == nullptr))) {
        ctx.error = "draft: null buffer or a negative count";
        return 1;
    }
    try {
        if (basalt::model::ModelSession* s = session_at(ctx, slot)) {
            *n = 0;
            if (basalt::model::Result r = s->draft_begin(anchor, pos, want); !r.ok()) {
                // A model with no drafter is not an error: it offers no drafts.
                if (r.status == basalt::model::Status::NotImplemented) return 0;
                ctx.error = r.message.empty() ? "the session refused the draft" : r.message;
                return 1;
            }
            int made = 0;
            if (basalt::model::Result r = s->draft_end(ids, chance, cap, made, {}); !r.ok()) {
                if (r.status == basalt::model::Status::NotImplemented) {
                    *n = 0;
                    return 0;
                }
                ctx.error = r.message.empty() ? "the session refused the drafts" : r.message;
                return 1;
            }
            *n = made;
            return 0;
        }
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return 1;
}

int32_t shim_own_window(void* vctx, int32_t slot, const float* chance, int32_t n) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    try {
        if (basalt::model::ModelSession* s = session_at(ctx, slot)) return s->own_window(chance, n);
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return -1;  // an exception ends in -1; its text is in last_error
}

int32_t shim_kept(void* vctx, int32_t slot, int32_t rows) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return on_session(ctx, slot, [rows](basalt::model::ModelSession& s) {
        basalt::model::ModelSession* session = &s;
        return s.decode_kept(&session, &rows, 1);
    });
}

int32_t shim_kv_trim(void* vctx, int32_t slot, int64_t positions) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return on_session(ctx, slot, [positions](basalt::model::ModelSession& s) {
        s.kv_trim(positions);
        return basalt::model::Result{};
    });
}

int32_t shim_trim_kv(void* vctx, int32_t slot, int64_t keep) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return on_session(ctx, slot, [keep](basalt::model::ModelSession& s) {
        (void) s.trim_kv(keep);  // the api drops the return value
        return basalt::model::Result{};
    });
}

int32_t shim_kv_room_take(void* vctx, int32_t slot) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return on_session(ctx, slot, [](basalt::model::ModelSession& s) {
        s.kv_room_take();
        return basalt::model::Result{};
    });
}

int32_t shim_vram_keep(void* vctx, int32_t slot, int64_t mib, int64_t* expert_slots) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    if (expert_slots == nullptr) {
        ctx.error.clear();
        ctx.error = "vram_keep: null expert_slots";
        return 1;
    }
    return on_session(ctx, slot, [mib, expert_slots](basalt::model::ModelSession& s) {
        int64_t slots = 0;
        const basalt::model::Result r = s.set_vram_reserve(mib, slots);
        if (r.ok()) *expert_slots = slots;
        return r;
    });
}

/// The word penalty of the slot: Basalt's own parse_logit_bias turns the request's list into one bias per
/// vocabulary entry, and set_logit_bias keeps it on the session's draws - the window draws read it through
/// draws_.bias() and a grammar redraw with no bias of its own keeps it (verify/sampling.cpp's sp = sampling_).
/// Null clears it; a model that takes no bias answers NotImplemented, which is an error with its text.
int32_t shim_logit_bias(void* vctx, int32_t slot, const char* list) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return on_session(ctx, slot, [&ctx, list](basalt::model::ModelSession& s) {
        if (list == nullptr) {
            ctx.logit_bias.clear();
            return s.set_logit_bias(nullptr);
        }
        const int32_t n_vocab = static_cast<int32_t>(ctx.started->model->desc().n_vocab);
        std::string why;
        if (!basalt::core::parse_logit_bias(list, n_vocab, ctx.logit_bias, why)) {
            ctx.logit_bias.clear();
            return basalt::model::Result{basalt::model::Status::Error, why};
        }
        return s.set_logit_bias(ctx.logit_bias.data());
    });
}

int64_t shim_state_bytes(void* vctx, int32_t slot) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    try {
        if (basalt::model::ModelSession* s = session_at(ctx, slot)) return static_cast<int64_t>(s->running_bytes());
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return -1;  // a negative answer is the error; its text is in last_error
}

int32_t shim_state_save(void* vctx, int32_t slot, int64_t pos, uint8_t* buf, int64_t cap, int64_t* len) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    if (cap < 0 || len == nullptr || (cap > 0 && buf == nullptr)) {
        ctx.error.clear();
        ctx.error = "state_save: null buffer";
        return 1;
    }
    return on_session(ctx, slot, [pos, buf, cap, len](basalt::model::ModelSession& s) {
        basalt::core::RunningState rs;
        if (const basalt::model::Result r = s.running_state(pos, true, rs); !r.ok()) return r;
        if (rs.bytes() > static_cast<size_t>(cap)) {
            return basalt::model::Result{basalt::model::Status::Error,
                                         "the running state is " + std::to_string(rs.bytes()) +
                                                 " bytes, the buffer holds " + std::to_string(cap)};
        }
        std::memcpy(buf, rs.head.data(), rs.head.size());
        std::string e;
        if (!basalt::core::running_copy_out(rs, buf, e)) {
            return basalt::model::Result{basalt::model::Status::Error, e};
        }
        *len = static_cast<int64_t>(rs.bytes());
        return basalt::model::Result{};
    });
}

int32_t shim_state_restore(void* vctx, int32_t slot, int64_t pos, const uint8_t* buf, int64_t len) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    if (len < 0 || (len > 0 && buf == nullptr)) {
        ctx.error.clear();
        ctx.error = "state_restore: null buffer";
        return 1;
    }
    return on_session(ctx, slot, [pos, buf, len](basalt::model::ModelSession& s) {
        basalt::core::RunningState rs;
        if (const basalt::model::Result r = s.running_state(pos, false, rs); !r.ok()) return r;
        if (rs.bytes() != static_cast<size_t>(len)) {
            return basalt::model::Result{basalt::model::Status::Error,
                                         "the running state is " + std::to_string(rs.bytes()) +
                                                 " bytes, the buffer holds " + std::to_string(len)};
        }
        std::string e;
        if (!basalt::core::running_copy_in(rs, buf, e)) {
            return basalt::model::Result{basalt::model::Status::Error, e};
        }
        return s.running_restored(pos, buf);
    });
}

int64_t shim_cells_bytes(void* vctx, int32_t slot, int64_t positions) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    try {
        if (basalt::model::ModelSession* s = session_at(ctx, slot)) return static_cast<int64_t>(s->cells_bytes(positions));
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return -1;  // a negative answer is the error; its text is in last_error
}

int32_t shim_cells_save(void* vctx, int32_t slot, int64_t positions, int64_t* id) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    if (id == nullptr) {
        ctx.error.clear();
        ctx.error = "cells_save: null id";
        return 1;
    }
    const int64_t fresh = ctx.next_cells_id++;
    return on_session(ctx, slot, [positions, fresh, &ctx, id](basalt::model::ModelSession& s) {
        std::vector<basalt::core::ConversationKv> kv;
        if (const basalt::model::Result r = s.save_cells(kv, positions); !r.ok()) return r;
        ctx.cells.emplace(fresh, std::move(kv));
        *id = fresh;
        return basalt::model::Result{};
    });
}

int32_t shim_cells_restore(void* vctx, int32_t slot, int64_t id, int64_t positions) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    const auto found = ctx.cells.find(id);
    if (found == ctx.cells.end()) {
        ctx.error.clear();
        ctx.error = "cells_restore: no cells under id " + std::to_string(id);
        return 1;
    }
    const auto& saved = found->second;
    // Basalt's order at this point (session_swap.cpp swap_in): restore_cells, the running state, then set_history.
    // This call restores the cells only: the running state comes from the Rust side's state_restore after it, and
    // set_history from the Rust side's set_history over the last two tokens of live, after that.
    return on_session(ctx, slot, [&saved, positions](basalt::model::ModelSession& s) {
        return s.restore_cells(saved, positions);
    });
}

int32_t shim_cells_drop(void* vctx, int64_t id) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    ctx.cells.erase(id);  // an unknown id is ok
    return 0;
}

int32_t shim_set_history(void* vctx, int32_t slot, const int32_t* tokens, int64_t n) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    if (n < 0 || (n > 0 && tokens == nullptr)) {
        ctx.error.clear();
        ctx.error = "set_history: null tokens";
        return 1;
    }
    return on_session(ctx, slot, [tokens, n](basalt::model::ModelSession& s) {
        return s.set_history(tokens, n);
    });
}

int32_t shim_grammar_begin(void* vctx, const char* json, int64_t len, const int32_t* prompt, int32_t n,
                           int32_t* on) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    if (on == nullptr || len < 0 || (len > 0 && json == nullptr) || n < 0 || (n > 0 && prompt == nullptr)) {
        ctx.error = "grammar_begin: null buffer";
        return 1;
    }
    try {
        if (!ctx.vocab.has_value()) {
            *on = 0;  // without a vocabulary the run goes without the guard
            return 0;
        }
        ctx.guard = std::make_unique<basalt::program::grammar::Guard>(*ctx.vocab);
        std::vector<int64_t> ids(static_cast<size_t>(n));
        for (int32_t i = 0; i < n; ++i) ids[static_cast<size_t>(i)] = prompt[i];
        std::string gerr;
        if (!ctx.guard->begin(std::string(json, static_cast<size_t>(len)), ids.data(), ids.size(), gerr)) {
            ctx.error = gerr.empty() ? "the grammar was refused" : gerr;
            ctx.guard.reset();
            return 1;
        }
        *on = ctx.guard->on() ? 1 : 0;
        return 0;
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    ctx.guard.reset();
    return 1;
}

int32_t shim_grammar_end(void* vctx) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    ctx.guard.reset();
    return 0;
}

int32_t shim_grammar_scan(void* vctx, const int32_t* picks, int32_t rows, int32_t first, int32_t count_window,
                          int32_t* miss) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    if (miss == nullptr || rows < 0 || first < 0 || first > rows || (rows > 0 && picks == nullptr)) {
        ctx.error = "grammar_scan: null buffer or a bad row count";
        return 1;
    }
    try {
        if (ctx.guard) {
            *miss = static_cast<int32_t>(ctx.guard->scan(picks, rows, first, count_window != 0));
        } else {
            *miss = -1;  // no guard: every pick is allowed
        }
        return 0;
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return 1;
}

int32_t shim_grammar_redraw(void* vctx, int32_t slot, int32_t row, int32_t* token, int32_t* verdict) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    if (token == nullptr || verdict == nullptr || row < 0) {
        ctx.error = "grammar_redraw: null buffer or a negative row";
        return 1;
    }
    try {
        if (!ctx.guard) {
            ctx.error = "grammar_redraw: no guard";
            return 1;
        }
        basalt::model::ModelSession* s = session_at(ctx, slot);
        if (s == nullptr) return 1;
        const int32_t r = row;
        const int32_t n_vocab = static_cast<int32_t>(ctx.started->model->desc().n_vocab);
        // An empty bias, as the task asks: the draw resamples the row under the grammar's mask and the fallback
        // reads the row's logits; a failed callback is an error with its text.
        std::vector<float> bias;
        std::string why;
        const basalt::program::grammar::Redraw result = ctx.guard->redraw(
            bias,
            [&s, r, &why](const uint32_t* allow_mask, size_t, int32_t& t) {
                const basalt::model::Result dr = s->resample_row(r, allow_mask, nullptr, t);
                if (!dr.ok()) why = dr.message;
                return dr.ok();
            },
            [&s, r, n_vocab, &why](std::vector<float>& logits) {
                logits.resize(static_cast<size_t>(n_vocab));
                const basalt::model::Result lr = s->copy_logits(r, logits.data());
                if (!lr.ok()) why = lr.message;
                return lr.ok();
            },
            *token);
        switch (result) {
        case basalt::program::grammar::Redraw::drawn:
            *verdict = 0;
            return 0;
        case basalt::program::grammar::Redraw::fallback:
            *verdict = 1;
            return 0;
        case basalt::program::grammar::Redraw::dead:
            *verdict = 2;
            return 0;
        case basalt::program::grammar::Redraw::failed:
            ctx.error = why.empty() ? "the masked draw failed" : why;
            return 1;
        }
        ctx.error = "an unknown redraw verdict";
        return 1;
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return 1;
}

int32_t shim_grammar_refine(void* vctx, int32_t* drafts, int32_t n, int32_t* kept) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    if (kept == nullptr || n < 0 || (n > 0 && drafts == nullptr)) {
        ctx.error = "grammar_refine: null buffer or a negative count";
        return 1;
    }
    try {
        if (ctx.guard) {
            // Pruning only: no append, no extend, stats kept, no extend room.
            const auto res = ctx.guard->refine_drafts(drafts, n, n, false, false, true, 0);
            *kept = res.n;
        } else {
            *kept = n;  // no guard: the drafts stay
        }
        return 0;
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return 1;
}

int32_t shim_image_encode(void* vctx, int32_t slot, const uint8_t* bytes, int64_t len, int32_t* n_rows, int32_t* nx,
                          int32_t* ny, int32_t* width) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    if (len < 0 || (len > 0 && bytes == nullptr) || n_rows == nullptr || nx == nullptr || ny == nullptr ||
        width == nullptr) {
        ctx.error.clear();
        ctx.error = "image_encode: null buffer";
        return 1;
    }
    ctx.image_rows.clear();  // encode_image fills the rows: the ones the last image left go away
    return on_session(ctx, slot, [bytes, len, n_rows, nx, ny, width, &ctx](basalt::model::ModelSession& s) {
        int made = 0;
        basalt::model::ImageGrid grid{};
        if (const basalt::model::Result r = s.encode_image(bytes, static_cast<size_t>(len), ctx.image_rows, made, grid);
            !r.ok()) {
            return r;
        }
        if (made <= 0) {
            return basalt::model::Result{basalt::model::Status::Error, "the image encoded no rows"};
        }
        *n_rows = made;
        *nx = grid.nx;
        *ny = grid.ny;
        *width = static_cast<int32_t>(ctx.image_rows.size() / static_cast<size_t>(made));
        return basalt::model::Result{};
    });
}

int32_t shim_image_rows(void* vctx, float* out, int64_t cap) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    if (cap < 0 || (cap > 0 && out == nullptr)) {
        ctx.error = "image_rows: null buffer";
        return 1;
    }
    if (ctx.image_rows.size() > static_cast<size_t>(cap)) {
        ctx.error = "image_rows: the buffer holds " + std::to_string(cap) + " floats, the rows " +
                    std::to_string(ctx.image_rows.size());
        return 1;
    }
    if (!ctx.image_rows.empty()) {
        std::memcpy(out, ctx.image_rows.data(), ctx.image_rows.size() * sizeof(float));
    }
    ctx.image_rows.clear();  // the rows are out: the engine frees them
    return 0;
}

int32_t shim_images_done(void* vctx, int32_t slot) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return on_session(ctx, slot, [](basalt::model::ModelSession& s) {
        s.images_done();
        return basalt::model::Result{};
    });
}

int32_t shim_prefill_image(void* vctx, int32_t slot, const float* rows, int32_t n_rows, int32_t width, int64_t pos,
                           int32_t nx, int32_t ny) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    if (n_rows < 0 || width < 0 || (n_rows > 0 && rows == nullptr)) {
        ctx.error.clear();
        ctx.error = "prefill_image: null rows";
        return 1;
    }
    (void) width;  // the session knows the width of its rows
    return on_session(ctx, slot, [rows, n_rows, pos, nx, ny](basalt::model::ModelSession& s) {
        basalt::model::ImageGrid grid{};
        grid.nx = nx;
        grid.ny = ny;
        return s.prefill_embeddings(rows, n_rows, pos, grid);
    });
}

const char* shim_last_error(void* vctx) {
    if (vctx == nullptr) return nullptr;
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return ctx.error.empty() ? nullptr : ctx.error.c_str();
}

/// The drafter's rows hook (capture mode): appends the rows of one lane 1 commit to the context and keeps the
/// first position; a call whose pos does not continue the last one (or whose width changes) ends in capture_error,
/// which capture_rows reports. The hook runs on the prompt-read thread while the context is quiet.
void capture_rows_hook(void* vctx, const float* rows, int n, int64_t pos, int width) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    if (!ctx.capture || !ctx.capture_error.empty()) return;
    if (n < 0 || width <= 0 || (n > 0 && rows == nullptr)) {
        ctx.capture_error = "capture: the drafter gave no rows";
        return;
    }
    if (n == 0) return;
    if (ctx.capture_rows.empty()) {
        ctx.capture_pos = pos;
        ctx.capture_width = width;
    } else {
        const int64_t have = static_cast<int64_t>(ctx.capture_rows.size()) / ctx.capture_width;
        if (width != ctx.capture_width) {
            ctx.capture_error = "capture: the rows changed width, " + std::to_string(width) + " after " +
                                std::to_string(ctx.capture_width);
            return;
        }
        const int64_t next = ctx.capture_pos + have;
        if (pos != next) {
            ctx.capture_error = "capture: the rows at position " + std::to_string(pos) +
                                " do not continue the ones at " + std::to_string(next);
            return;
        }
    }
    ctx.capture_rows.insert(ctx.capture_rows.end(), rows, rows + static_cast<size_t>(n) * width);
}

int32_t shim_capture_on(void* vctx, int32_t on) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    try {
        if (on != 0) {
            ctx.capture_rows.clear();
            ctx.capture_pos = 0;
            ctx.capture_width = 0;
            ctx.capture_error.clear();
            ctx.capture = true;
            basalt::core::set_dflash2_rows_hook(&capture_rows_hook, &ctx);
        } else {
            basalt::core::set_dflash2_rows_hook(nullptr, nullptr);
            ctx.capture = false;
            ctx.capture_rows.clear();
            ctx.capture_error.clear();
        }
        return 0;
    } catch (const std::exception& e) {
        ctx.error = e.what();
    } catch (...) {
        ctx.error = "an unknown C++ exception";
    }
    return 1;
}

int32_t shim_capture_rows(void* vctx, float* out, int64_t cap, int64_t* pos, int32_t* n, int32_t* width) {
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    ctx.error.clear();
    if (!ctx.capture_error.empty()) {
        ctx.error = ctx.capture_error;
        ctx.capture_error.clear();
        ctx.capture_rows.clear();
        return 1;
    }
    if (pos == nullptr || n == nullptr || width == nullptr) {
        ctx.error = "capture_rows: null output";
        return 1;
    }
    if (cap < 0 || (cap > 0 && out == nullptr)) {
        ctx.error = "capture_rows: null buffer";
        return 1;
    }
    if (!ctx.capture) {
        ctx.error = "capture_rows: the hook is not installed";
        return 1;
    }
    if (ctx.capture_rows.empty()) {
        ctx.error = "capture_rows: the drafter gave no rows";
        return 1;
    }
    const int64_t floats = static_cast<int64_t>(ctx.capture_rows.size());
    if (floats > cap) {
        ctx.error = "capture_rows: the buffer holds " + std::to_string(cap) + " floats, the rows " +
                    std::to_string(floats);
        return 1;
    }
    std::memcpy(out, ctx.capture_rows.data(), static_cast<size_t>(floats) * sizeof(float));
    *pos = ctx.capture_pos;
    *n = static_cast<int32_t>(floats / ctx.capture_width);
    *width = ctx.capture_width;
    ctx.capture_rows.clear();  // the rows are out: the next piece starts fresh
    return 0;
}

}  // namespace

namespace basalt::program::serve {

// The exact signature of session_engine.hpp. ModelFile (basalt::core) is forward-declared by adapter.hpp and
// taken by reference only; CommonOptions (basalt::program) comes whole from options.hpp, because run_session reads
// its max_context for the api.
int run_session(CommonOptions& o, basalt::core::ModelFile& file, const basalt::model::ModelAdapter& adapter,
                basalt::model::Started& started) {
    (void) adapter;
    // e5_main runs to the end before run_session returns, so a local ctx outlives every call the api makes.
    ShimCtx ctx;
    if (started.model == nullptr) {
        std::fprintf(stderr, "e5: run_session got no loaded model\n");
        return 1;
    }
    ctx.started = &started;
    if (o.grammar) {   // the token texts the grammar walks, read from the pack's tokenizer files, as session_engine does
        std::vector<uint8_t> vocab_json;
        std::vector<uint8_t> types_json;
        std::string gerr;
        basalt::program::grammar::PackVocab pv;
        std::vector<int32_t> ends(o.eos_ids.begin(), o.eos_ids.end());
        if (!basalt::core::read_range(file.range("tokenizer/vocab.json"), vocab_json, gerr) ||
            !basalt::core::read_range(file.range("tokenizer/token_type.json"), types_json, gerr) ||
            !basalt::program::grammar::vocab_from_pack(
                std::string_view(reinterpret_cast<const char*>(vocab_json.data()), vocab_json.size()),
                std::string_view(reinterpret_cast<const char*>(types_json.data()), types_json.size()),
                static_cast<size_t>(started.model->desc().n_vocab), ends, pv, gerr)) {
            std::fprintf(stderr, "e5: --grammar on: %s\n", gerr.c_str());
            return 1;
        }
        ctx.vocab.emplace(std::move(pv));
    }
    E5Api api = {};
    api.ctx = &ctx;
    api.n_sessions = static_cast<int32_t>(started.sessions.size());
    api.n_vocab = static_cast<int32_t>(started.model->desc().n_vocab);
    api.max_context = o.max_context;
    api.max_window = &shim_max_window;
    api.prepare = &shim_prepare;
    api.kv_back = &shim_kv_back;
    api.prefill = &shim_prefill;
    api.end_prompt = &shim_end_prompt;
    api.decode = &shim_decode;
    api.kept = &shim_kept;
    api.draft = &shim_draft;
    api.own_window = &shim_own_window;
    api.kv_trim = &shim_kv_trim;
    api.trim_kv = &shim_trim_kv;
    api.kv_room_take = &shim_kv_room_take;
    api.state_bytes = &shim_state_bytes;
    api.state_save = &shim_state_save;
    api.state_restore = &shim_state_restore;
    api.grammar_begin = &shim_grammar_begin;
    api.grammar_end = &shim_grammar_end;
    api.grammar_scan = &shim_grammar_scan;
    api.grammar_redraw = &shim_grammar_redraw;
    api.grammar_refine = &shim_grammar_refine;
    api.round_begin = &shim_round_begin;
    api.image_encode = &shim_image_encode;
    api.image_rows = &shim_image_rows;
    api.images_done = &shim_images_done;
    api.prefill_image = &shim_prefill_image;
    api.last_error = &shim_last_error;
    api.capture_on = &shim_capture_on;
    api.capture_rows = &shim_capture_rows;
    api.cells_bytes = &shim_cells_bytes;
    api.cells_save = &shim_cells_save;
    api.cells_restore = &shim_cells_restore;
    api.cells_drop = &shim_cells_drop;
    api.set_history = &shim_set_history;
    api.vram_keep = &shim_vram_keep;
    api.logit_bias = &shim_logit_bias;
    return e5_main(&api);
}

}  // namespace basalt::program::serve