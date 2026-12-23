//! The four checks of the conversation memory, all against one fake E5Api written in Rust, the same fake the
//! bridge tests use plus the three state calls: the resume function's four cases, the calls of a run with one
//! stop, the same input again, a snapshot here and two runs over live plus two tokens, the limit of three
//! snapshots keeping the first, and an engine error emptying the conversation.

use engine_core::{resume_at, Conversation, Engine, Snapshot};
use std::ffi::{c_char, c_void, CString};

/// The fake model's vocabulary: the logits ramp of the fake decode runs over it.
const VOCAB: i32 = 300;

/// The size the fake's running state holds: every snapshot is this many bytes of a position pattern.
const STATE_BYTES: usize = 6;

/// One call the fake engine saw, with the fields that matter to the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    MaxWindow { slot: i32 },
    KvBack { slot: i32, positions: i64 },
    Prefill { slot: i32, tokens: Vec<i32>, pos: i64, rows_after: i64, total: i32, more: bool },
    StateBytes { slot: i32 },
    StateSave { slot: i32, pos: i64, cap: i64 },
    StateRestore { slot: i32, pos: i64, len: i64 },
    EndPrompt { slot: i32 },
    Decode { slot: i32, tokens: Vec<i32>, pos: i64, logits: bool },
    Kept { slot: i32, rows: i32 },
    KvTrim { slot: i32, positions: i64 },
    TrimKv { slot: i32, keep: i64 },
    KvRoomTake { slot: i32 },
}

/// The fake engine: records every call, answers max_window with its own number, hands one token per row from
/// `emit`, keeps every state it saved by position, and can fail decode on purpose.
struct Fake {
    calls: Vec<Call>,
    error: String,
    max_window: i32,
    fail_decode: bool,
    emit: Vec<i32>,
    emit_next: usize,
    states: Vec<(i64, Vec<u8>)>,
}

extern "C" fn fake_max_window(ctx: *mut c_void, slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::MaxWindow { slot });
    fake.max_window
}

extern "C" fn fake_kv_back(ctx: *mut c_void, slot: i32, positions: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::KvBack { slot, positions });
    0
}

extern "C" fn fake_prefill(
    ctx: *mut c_void,
    slot: i32,
    tokens: *const i32,
    n: i32,
    pos: i64,
    rows_after: i64,
    total: i32,
    more: i32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    // SAFETY: tokens points at n live i32 the caller owns for the call.
    let tokens = unsafe { std::slice::from_raw_parts(tokens, n as usize) }.to_vec();
    fake.calls.push(Call::Prefill {
        slot,
        tokens,
        pos,
        rows_after,
        total,
        more: more != 0,
    });
    0
}

extern "C" fn fake_state_bytes(ctx: *mut c_void, slot: i32) -> i64 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::StateBytes { slot });
    STATE_BYTES as i64
}

extern "C" fn fake_state_save(ctx: *mut c_void, slot: i32, pos: i64, buf: *mut u8, cap: i64, len: *mut i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::StateSave { slot, pos, cap });
    if cap < STATE_BYTES as i64 {
        fake.error = format!(
            "the fake state is {} bytes, the buffer holds {}",
            STATE_BYTES, cap
        );
        return 1;
    }
    let pattern: Vec<u8> = (0..STATE_BYTES).map(|i| (pos as u8).wrapping_add(i as u8)).collect();
    // SAFETY: buf holds cap >= STATE_BYTES live bytes the caller owns for the call, and len is the caller's own.
    unsafe {
        std::slice::from_raw_parts_mut(buf, STATE_BYTES).copy_from_slice(&pattern);
        if !len.is_null() {
            *len = STATE_BYTES as i64;
        }
    }
    match fake.states.iter_mut().find(|(p, _)| *p == pos) {
        Some(entry) => entry.1 = pattern,
        None => fake.states.push((pos, pattern)),
    }
    0
}

extern "C" fn fake_state_restore(ctx: *mut c_void, slot: i32, pos: i64, buf: *const u8, len: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::StateRestore { slot, pos, len });
    if len != STATE_BYTES as i64 {
        fake.error = format!(
            "the fake state is {} bytes, the buffer holds {}",
            STATE_BYTES, len
        );
        return 1;
    }
    // The bytes are the caller's own: the fake only checks the size, the pattern is its own bookkeeping.
    let _ = buf;
    0
}

extern "C" fn fake_end_prompt(ctx: *mut c_void, slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::EndPrompt { slot });
    0
}

extern "C" fn fake_decode(
    ctx: *mut c_void,
    slot: i32,
    tokens: *const i32,
    n: i32,
    pos: i64,
    row_tokens: *mut i32,
    logits: *mut f32,
) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    // SAFETY: tokens points at n live i32 the caller owns for the call.
    let tokens = unsafe { std::slice::from_raw_parts(tokens, n as usize) }.to_vec();
    fake.calls.push(Call::Decode {
        slot,
        tokens,
        pos,
        logits: !logits.is_null(),
    });
    if fake.fail_decode {
        fake.error = "fake decode blew up".to_string();
        return 1;
    }
    // SAFETY: the caller gives n row_tokens slots and, when logits is not null, the vocabulary's floats.
    unsafe {
        for (index, row) in std::slice::from_raw_parts_mut(row_tokens, n as usize)
            .iter_mut()
            .enumerate()
        {
            *row = fake.emit.get(fake.emit_next + index).copied().unwrap_or(-1);
        }
        fake.emit_next += n.max(0) as usize;
        if !logits.is_null() {
            for (id, logit) in std::slice::from_raw_parts_mut(logits, VOCAB as usize)
                .iter_mut()
                .enumerate()
            {
                *logit = id as f32;
            }
        }
    }
    0
}

extern "C" fn fake_kept(ctx: *mut c_void, slot: i32, rows: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::Kept { slot, rows });
    0
}

extern "C" fn fake_kv_trim(ctx: *mut c_void, slot: i32, positions: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::KvTrim { slot, positions });
    0
}

extern "C" fn fake_trim_kv(ctx: *mut c_void, slot: i32, keep: i64) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::TrimKv { slot, keep });
    0
}

extern "C" fn fake_kv_room_take(ctx: *mut c_void, slot: i32) -> i32 {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    fake.calls.push(Call::KvRoomTake { slot });
    0
}

extern "C" fn fake_last_error(ctx: *mut c_void) -> *const c_char {
    // SAFETY: ctx is the pointer to the Fake this test owns, kept alive for the call.
    let fake = unsafe { &mut *(ctx as *mut Fake) };
    if fake.error.is_empty() {
        return std::ptr::null();
    }
    // The text must outlive the call: a leaked copy; the test process ends soon after.
    match CString::new(fake.error.clone()) {
        Ok(text) => text.into_raw(),
        Err(_) => std::ptr::null(),
    }
}

/// The api the fake answers through, and the pointer to the fake itself.
fn fake_api(fake: &mut Fake) -> (engine_core::E5Api, *mut Fake) {
    // The test owns the Fake; the api points at it and the test keeps it alive for the call.
    let ptr = fake as *mut Fake;
    let api = engine_core::E5Api {
        ctx: ptr as *mut c_void,
        n_sessions: 4,
        n_vocab: VOCAB,
        max_window: Some(fake_max_window),
        prepare: None,
        kv_back: Some(fake_kv_back),
        prefill: Some(fake_prefill),
        end_prompt: Some(fake_end_prompt),
        decode: Some(fake_decode),
        kept: Some(fake_kept),
        kv_trim: Some(fake_kv_trim),
        trim_kv: Some(fake_trim_kv),
        kv_room_take: Some(fake_kv_room_take),
        state_bytes: Some(fake_state_bytes),
        state_save: Some(fake_state_save),
        state_restore: Some(fake_state_restore),
        last_error: Some(fake_last_error),
    };
    (api, ptr)
}

fn fake_with(emit: Vec<i32>, fail_decode: bool) -> Fake {
    Fake {
        calls: Vec::new(),
        error: String::new(),
        max_window: 21,
        fail_decode,
        emit,
        emit_next: 0,
        states: Vec::new(),
    }
}

fn snapshot_at(pos: i64) -> Snapshot {
    Snapshot {
        pos,
        bytes: vec![0u8; STATE_BYTES],
    }
}

fn positions(snapshots: &[Snapshot]) -> Vec<i64> {
    snapshots.iter().map(|s| s.pos).collect()
}

#[test]
fn the_resume_function_picks_where_a_new_input_resumes() {
    // Append: the input starts with all of live and live is short enough.
    let live = vec![1, 2, 3];
    let input = vec![1, 2, 3, 4, 5];
    assert_eq!(resume_at(&live, &[], &input), 3);
    // Change after a snapshot: the input leaves live at the position after the snapshot, so the snapshot holds.
    let snapshots = vec![snapshot_at(2)];
    let live = vec![1, 2, 3];
    let input = vec![1, 2, 9, 4, 5];
    assert_eq!(resume_at(&live, &snapshots, &input), 2);
    // Change before every snapshot: the common prefix holds no snapshot at all.
    let snapshots = vec![snapshot_at(2), snapshot_at(4)];
    let live = vec![1, 2, 3, 4, 5];
    let input = vec![0, 1, 2, 3, 4, 5, 6];
    assert_eq!(resume_at(&live, &snapshots, &input), 0);
    // The same input again: live is longer than the input, so the largest snapshot at or below n - 1 holds.
    let snapshots = vec![snapshot_at(2), snapshot_at(4)];
    let live = vec![1, 2, 3, 4, 5, 7, 8];
    let input = vec![1, 2, 3, 4, 5];
    assert_eq!(resume_at(&live, &snapshots, &input), 4);
}

#[test]
fn a_run_with_one_stop_and_the_same_input_again_make_the_calls() {
    let mut fake = fake_with(vec![100, 101, 102, 103, 104, 105, 106, 107], false);
    let (api, ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let input: Vec<i32> = (1..=8).collect();
    let mut conv = Conversation::new(0);

    // A: a new conversation over the eight tokens with one stop at K = n / 2 = 4.
    let a = conv.run(&engine, &input, &[4], 2).expect("the fake engine serves");
    assert_eq!(a.resumed_at, 0);
    assert_eq!(a.tokens, vec![100, 101]);
    // live is exactly what the engine consumed: the input plus every generated token but the last.
    assert_eq!(conv.live(), &[1, 2, 3, 4, 5, 6, 7, 8, 100]);
    assert_eq!(positions(conv.snapshots()), vec![4]);

    // B: the same input again, with no stops: it resumes at the snapshot at 4.
    let b = conv.run(&engine, &input, &[], 2).expect("the fake engine serves");
    assert_eq!(b.resumed_at, 4);
    assert_eq!(b.tokens, vec![102, 103]);

    // The snapshot here: live is [1..8, 102], so it sits at 9 next to the one at 4.
    let here = conv.snapshot_here(&engine).expect("the fake engine serves");
    assert_eq!(here, 9);
    assert_eq!(positions(conv.snapshots()), vec![4, 9]);

    // C: live plus two tokens: the resume point is live.len() (9), where the engine already holds the state,
    // so no state_restore comes even though a snapshot sits at 9.
    let mut input2 = conv.live().to_vec();
    input2.extend_from_slice(&[201, 202]);
    let c = conv.run(&engine, &input2, &[], 2).expect("the fake engine serves");
    assert_eq!(c.resumed_at, 9);
    assert_eq!(c.tokens, vec![104, 105]);

    // D: the same input again: live is longer now, so it resumes at the snapshot at 9 and restores it once.
    let d = conv.run(&engine, &input2, &[], 2).expect("the fake engine serves");
    assert_eq!(d.resumed_at, 9);
    assert_eq!(d.tokens, vec![106, 107]);

    // SAFETY: ptr is the pointer to the Fake this test owns and keeps alive.
    let calls = unsafe { &(*ptr).calls };
    // A: max_window, kv_back of 8 + 21, no state to restore at 0, trim_kv of 8 + 4096, kv_trim of 29,
    // kv_room_take; the part [0, 4) of the read (total 7, more: the part before the end), the snapshot at 4,
    // then the part [4, 7) (total 3, no more part); end_prompt; the two windows, each preceded by kv_back of
    // pos + 1 and followed by kept. No kv_trim(0): the conversation stays on the card.
    // B: max_window, kv_back of 29, the restore of the state at 4, trim_kv, kv_trim, kv_room_take; live cuts to
    // 4 and the snapshot stays; the one part [4, 7); end_prompt; the two windows again.
    // The snapshot here: the state bytes and the save at 9.
    // C: max_window, kv_back of 11 + 21, no restore at live.len() (9), trim_kv of 11 + 4096, kv_trim,
    // kv_room_take; the one part [9, 10); end_prompt; the two windows.
    // D: the same again with the restore of the state at 9, once; the one part [9, 10); the two windows.
    assert_eq!(
        calls,
        &vec![
            Call::MaxWindow { slot: 0 },
            Call::KvBack { slot: 0, positions: 29 },
            Call::TrimKv { slot: 0, keep: 4104 },
            Call::KvTrim { slot: 0, positions: 29 },
            Call::KvRoomTake { slot: 0 },
            Call::Prefill {
                slot: 0,
                tokens: vec![1, 2, 3, 4],
                pos: 0,
                rows_after: 0,
                total: 7,
                more: true
            },
            Call::StateBytes { slot: 0 },
            Call::StateSave { slot: 0, pos: 4, cap: STATE_BYTES as i64 },
            Call::Prefill {
                slot: 0,
                tokens: vec![5, 6, 7],
                pos: 4,
                rows_after: 0,
                total: 3,
                more: false
            },
            Call::EndPrompt { slot: 0 },
            Call::KvBack { slot: 0, positions: 8 },
            Call::Decode { slot: 0, tokens: vec![8], pos: 7, logits: true },
            Call::Kept { slot: 0, rows: 1 },
            Call::KvBack { slot: 0, positions: 9 },
            Call::Decode { slot: 0, tokens: vec![100], pos: 8, logits: false },
            Call::Kept { slot: 0, rows: 1 },
            Call::MaxWindow { slot: 0 },
            Call::KvBack { slot: 0, positions: 29 },
            Call::StateRestore { slot: 0, pos: 4, len: STATE_BYTES as i64 },
            Call::TrimKv { slot: 0, keep: 4104 },
            Call::KvTrim { slot: 0, positions: 29 },
            Call::KvRoomTake { slot: 0 },
            Call::Prefill {
                slot: 0,
                tokens: vec![5, 6, 7],
                pos: 4,
                rows_after: 0,
                total: 3,
                more: false
            },
            Call::EndPrompt { slot: 0 },
            Call::KvBack { slot: 0, positions: 8 },
            Call::Decode { slot: 0, tokens: vec![8], pos: 7, logits: true },
            Call::Kept { slot: 0, rows: 1 },
            Call::KvBack { slot: 0, positions: 9 },
            Call::Decode { slot: 0, tokens: vec![102], pos: 8, logits: false },
            Call::Kept { slot: 0, rows: 1 },
            Call::StateBytes { slot: 0 },
            Call::StateSave { slot: 0, pos: 9, cap: STATE_BYTES as i64 },
            Call::MaxWindow { slot: 0 },
            Call::KvBack { slot: 0, positions: 32 },
            Call::TrimKv { slot: 0, keep: 4107 },
            Call::KvTrim { slot: 0, positions: 32 },
            Call::KvRoomTake { slot: 0 },
            Call::Prefill {
                slot: 0,
                tokens: vec![201],
                pos: 9,
                rows_after: 0,
                total: 1,
                more: false
            },
            Call::EndPrompt { slot: 0 },
            Call::KvBack { slot: 0, positions: 11 },
            Call::Decode { slot: 0, tokens: vec![202], pos: 10, logits: true },
            Call::Kept { slot: 0, rows: 1 },
            Call::KvBack { slot: 0, positions: 12 },
            Call::Decode { slot: 0, tokens: vec![104], pos: 11, logits: false },
            Call::Kept { slot: 0, rows: 1 },
            Call::MaxWindow { slot: 0 },
            Call::KvBack { slot: 0, positions: 32 },
            Call::StateRestore { slot: 0, pos: 9, len: STATE_BYTES as i64 },
            Call::TrimKv { slot: 0, keep: 4107 },
            Call::KvTrim { slot: 0, positions: 32 },
            Call::KvRoomTake { slot: 0 },
            Call::Prefill {
                slot: 0,
                tokens: vec![201],
                pos: 9,
                rows_after: 0,
                total: 1,
                more: false
            },
            Call::EndPrompt { slot: 0 },
            Call::KvBack { slot: 0, positions: 11 },
            Call::Decode { slot: 0, tokens: vec![202], pos: 10, logits: true },
            Call::Kept { slot: 0, rows: 1 },
            Call::KvBack { slot: 0, positions: 12 },
            Call::Decode { slot: 0, tokens: vec![106], pos: 11, logits: false },
            Call::Kept { slot: 0, rows: 1 },
        ]
    );
}

#[test]
fn the_limit_of_three_keeps_the_first_snapshot() {
    let mut fake = fake_with(vec![100, 101, 102, 103, 104, 105], false);
    let (api, _ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let input: Vec<i32> = (1..=8).collect();
    let mut conv = Conversation::new(0);

    // One run per stop set, each resuming at the largest snapshot of the last: 0, then 4, then 6. The third run
    // takes its fourth snapshot (at 7, the end of the read): the limit of three lets the oldest of the others
    // (4) leave, and the first (2) always stays.
    let first = conv.run(&engine, &input, &[2, 4], 1).expect("the fake engine serves");
    assert_eq!(first.resumed_at, 0);
    assert_eq!(positions(conv.snapshots()), vec![2, 4]);
    let second = conv.run(&engine, &input, &[6], 1).expect("the fake engine serves");
    assert_eq!(second.resumed_at, 4);
    assert_eq!(positions(conv.snapshots()), vec![2, 4, 6]);
    let third = conv.run(&engine, &input, &[7], 1).expect("the fake engine serves");
    assert_eq!(third.resumed_at, 6);
    assert_eq!(positions(conv.snapshots()), vec![2, 6, 7]);
}

#[test]
fn an_engine_error_empties_the_conversation() {
    let mut fake = fake_with(vec![100, 101, 102, 103], false);
    let (api, _ptr) = fake_api(&mut fake);
    let engine = Engine::new(api);
    let input: Vec<i32> = (1..=8).collect();
    let mut conv = Conversation::new(0);

    conv.run(&engine, &input, &[4], 1).expect("the first run serves");
    assert!(!conv.live().is_empty());
    assert_eq!(positions(conv.snapshots()), vec![4]);

    // The second run reads its part and then its decode fails: the error comes back and the conversation empties
    // out, half-read never to be reused.
    fake.fail_decode = true;
    let error = conv.run(&engine, &input, &[], 1).expect_err("the decode fails");
    assert_eq!(error, "fake decode blew up");
    assert!(conv.live().is_empty());
    assert!(conv.snapshots().is_empty());
}