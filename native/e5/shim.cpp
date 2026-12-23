// native/e5/shim.cpp - Basalt's run_session over the bridge: it fills one E5Api from the started model and its
// sessions and hands it to Rust's e5_main. Every call checks the slot, maps onto one ModelSession call (the order
// and the fields follow adapter_prompt in src/program/generate/adapter.cpp) and catches every C++ exception, so
// nothing unwinds into Rust.
#include "e5_api.h"

#include "basalt/core/checkpoint_transfer.hpp"
#include "basalt/kernels/sampler.hpp"
#include "basalt/model/adapter.hpp"
#include "basalt/program/options.hpp"

#include <cstdio>
#include <cstring>
#include <exception>
#include <string>
#include <utility>

namespace {

/// What the api's ctx points at: the started model with its sessions, and the text of the last error.
struct ShimCtx {
    basalt::model::Started* started = nullptr;
    std::string error;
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
    return on_session(ctx, slot, [tokens, n, pos, rows_after, total, more, stop](basalt::model::ModelSession& s) {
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
    return on_session(ctx, slot, [tokens, n, pos, row_tokens, logits, own_drafts, sampling](basalt::model::ModelSession& s) {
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

const char* shim_last_error(void* vctx) {
    if (vctx == nullptr) return nullptr;
    ShimCtx& ctx = *static_cast<ShimCtx*>(vctx);
    return ctx.error.empty() ? nullptr : ctx.error.c_str();
}

}  // namespace

namespace basalt::program::serve {

// The exact signature of session_engine.hpp. ModelFile (basalt::core) is forward-declared by adapter.hpp and
// taken by reference only; CommonOptions (basalt::program) comes whole from options.hpp, because run_session reads
// its max_context for the api.
int run_session(CommonOptions& o, basalt::core::ModelFile& file, const basalt::model::ModelAdapter& adapter,
                basalt::model::Started& started) {
    (void) file;
    (void) adapter;
    // e5_main runs to the end before run_session returns, so a local ctx outlives every call the api makes.
    ShimCtx ctx;
    if (started.model == nullptr) {
        std::fprintf(stderr, "e5: run_session got no loaded model\n");
        return 1;
    }
    ctx.started = &started;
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
    api.last_error = &shim_last_error;
    return e5_main(&api);
}

}  // namespace basalt::program::serve