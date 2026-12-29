//! Tests of the pure decision rule of engine-guard (task 1), written from
//! the signatures and the promise text only. Limits used everywhere:
//! GUARD_RAM_MIB = 3072, GUARD_CARD_MIB = 300.

use engine_guard::decision::{Action, CardSample, Decision, Engine, Limits};

const RAM_LIMIT: u64 = 3072;
const CARD_LIMIT: u64 = 300;

fn limits() -> Limits {
    Limits {
        ram_mib: RAM_LIMIT,
        card_mib: CARD_LIMIT,
    }
}

/// One engine with three pids and the given gpus.
fn eng(pid_engine: i32, gpus: &[u32]) -> Engine {
    Engine {
        pid_watch: pid_engine - 2,
        pid_server: pid_engine - 1,
        pid_engine,
        gpus: gpus.to_vec(),
        start_watch: 10,
        start_server: 20,
        start_engine: 30,
    }
}

fn card(index: u32, free_mib: u64, display: bool) -> CardSample {
    CardSample {
        index,
        free_mib,
        display,
    }
}

// Action has no PartialEq/Debug, so compare by hand.

fn expect_none(got: Option<Action>, what: &str) {
    if got.is_some() {
        panic!("{}: expected None, got Some(_)", what);
    }
}

fn expect_stop_ram(got: Option<Action>, pid_engine: i32, second: bool, what: &str) {
    match got {
        Some(Action::StopRam {
            pid_engine: got_pid,
            second: got_second,
        }) => {
            assert_eq!(got_pid, pid_engine, "{}: wrong pid_engine", what);
            assert_eq!(got_second, second, "{}: wrong second", what);
        }
        _ => panic!("{}: expected StopRam, got {:?}", what, got.is_some()),
    }
}

fn expect_stop_card(got: Option<Action>, pid_engine: i32, card_index: u32, what: &str) {
    match got {
        Some(Action::StopCard {
            pid_engine: got_pid,
            card: got_card,
        }) => {
            assert_eq!(got_pid, pid_engine, "{}: wrong pid_engine", what);
            assert_eq!(got_card, card_index, "{}: wrong card", what);
        }
        _ => panic!("{}: expected StopCard", what),
    }
}

/// Goal's example: limits ram 3072, card 300; one engine, no cards; ram
/// readings 3000, 3100, 3000, 2900 give None, None, None, then
/// Some(StopRam{second:false}) at the fourth reading, not before.
#[test]
fn goal_example_stop_at_fourth_reading() {
    let mut d = Decision::new();
    let l = limits();
    let engines = vec![eng(100, &[])];
    expect_none(d.decide(Some(3000), &[], &engines, &l), "reading 1 (3000)");
    expect_none(d.decide(Some(3100), &[], &engines, &l), "reading 2 (3100)");
    expect_none(d.decide(Some(3000), &[], &engines, &l), "reading 3 (3000)");
    expect_stop_ram(
        d.decide(Some(2900), &[], &engines, &l),
        100,
        false,
        "reading 4 (2900)",
    );
}

/// A reading exactly at the limit (3072) resets the counter, 3071 does
/// count as low (it is below the limit).
#[test]
fn at_limit_resets_below_limit_counts() {
    let mut d = Decision::new();
    let l = limits();
    let engines = vec![eng(100, &[])];
    expect_none(d.decide(Some(3072), &[], &engines, &l), "at the limit");
    assert_eq!(d.ram_low, 0, "at the limit must reset the counter");
    expect_none(d.decide(Some(3071), &[], &engines, &l), "below the limit");
    assert_eq!(d.ram_low, 1, "3071 is low and must count");
    // Back at the limit: reset from 1 to 0, so the next two lows stop.
    expect_none(d.decide(Some(3072), &[], &engines, &l), "at the limit again");
    expect_none(d.decide(Some(3071), &[], &engines, &l), "low again");
    expect_stop_ram(
        d.decide(Some(3071), &[], &engines, &l),
        100,
        false,
        "second consecutive low",
    );
}

/// A None reading leaves the counters untouched (and still counts as a
/// tick: tick counts every call, including calls whose ram_mib is None).
#[test]
fn none_reading_leaves_counters_and_counts_as_tick() {
    let mut d = Decision::new();
    let l = limits();
    let engines = vec![eng(100, &[])];
    expect_none(d.decide(Some(3000), &[], &engines, &l), "first low");
    assert_eq!(d.ram_low, 1);
    expect_none(d.decide(None, &[], &engines, &l), "None reading");
    assert_eq!(d.ram_low, 1, "None must leave ram_low untouched");
    expect_none(d.decide(Some(3100), &[], &engines, &l), "high reading");
    assert_eq!(d.ram_low, 0, "high reading resets");
    expect_none(d.decide(None, &[], &engines, &l), "None after reset");
    assert_eq!(d.ram_low, 0);
    expect_none(d.decide(Some(3000), &[], &engines, &l), "low again");
    expect_stop_ram(
        d.decide(Some(3000), &[], &engines, &l),
        100,
        false,
        "second low after None readings",
    );
    assert_eq!(d.tick, 6, "tick counts every call, None included");
}

/// Two engines with cards, one engine's cards all display=false: the RAM
/// stop picks that engine first and pending is the other with
/// due_tick = tick + 5. While pending is set there is no RAM stop before
/// due_tick even with ram_low >= 2 (the ticks between the first stop and
/// due_tick give None with RAM low all the time); at due_tick with
/// ram_low >= 2 it gives StopRam{second:true}.
#[test]
fn two_engines_monitor_free_first_then_pending_second() {
    let mut d = Decision::new();
    let l = limits();
    let engines = vec![eng(101, &[0]), eng(102, &[1])];
    let cards = vec![card(0, 5000, false), card(1, 5000, true)];
    expect_none(d.decide(Some(3000), &cards, &engines, &l), "first low");
    expect_stop_ram(
        d.decide(Some(3000), &cards, &engines, &l),
        101,
        false,
        "second low: monitor-free engine first",
    );
    let pending = d
        .pending
        .as_ref()
        .expect("pending must be set after the first stop");
    assert_eq!(pending.pid_engine, 102, "pending is the other engine");
    assert_eq!(pending.due_tick, d.tick + 5, "due_tick = tick + 5");
    // Ticks between the first stop and due_tick: None even with RAM low.
    for i in 0..4 {
        expect_none(
            d.decide(Some(2900), &cards, &engines, &l),
            &format!("tick between stop and due_tick #{}", i + 1),
        );
    }
    // The call at due_tick (tick == due_tick) with ram_low >= 2: second stop.
    expect_stop_ram(
        d.decide(Some(2900), &cards, &engines, &l),
        102,
        true,
        "at due_tick",
    );
    assert!(d.pending.is_none(), "pending consumed by the second stop");
}

/// With pending set and ram_low reset before due_tick, at due_tick the
/// decision is None and pending is dropped.
#[test]
fn pending_dropped_when_ram_reset_before_due() {
    let mut d = Decision::new();
    let l = limits();
    let engines = vec![eng(101, &[0]), eng(102, &[1])];
    let cards = vec![card(0, 5000, false), card(1, 5000, true)];
    expect_none(d.decide(Some(3000), &cards, &engines, &l), "first low");
    expect_stop_ram(
        d.decide(Some(3000), &cards, &engines, &l),
        101,
        false,
        "first stop",
    );
    assert!(d.pending.is_some());
    // High readings until due_tick: ram_low is reset, stays below 2.
    for i in 0..4 {
        expect_none(
            d.decide(Some(8000), &cards, &engines, &l),
            &format!("high reading #{}", i + 1),
        );
    }
    // At due_tick ram_low is 0 (< 2): None and pending dropped.
    expect_none(d.decide(Some(8000), &cards, &engines, &l), "at due_tick");
    assert!(d.pending.is_none(), "pending must be dropped");
}

/// A display card at 299 in two readings in a row gives, at the second
/// one, StopCard{card, pid_engine} of the engine using that card; 300
/// resets the counter; a non-display card below the limit does not count.
#[test]
fn card_stop_at_two_low_readings_300_resets() {
    let mut d = Decision::new();
    let l = limits();
    let engines = vec![eng(100, &[0])];
    expect_none(
        d.decide(Some(8000), &[card(0, 299, true)], &engines, &l),
        "first 299",
    );
    expect_stop_card(
        d.decide(Some(8000), &[card(0, 299, true)], &engines, &l),
        100,
        0,
        "second 299 in a row",
    );
    // After the stop the counter is reset; 300 is at the limit: no count.
    expect_none(
        d.decide(Some(8000), &[card(0, 300, true)], &engines, &l),
        "300 is at the limit",
    );
    expect_none(
        d.decide(Some(8000), &[card(0, 299, true)], &engines, &l),
        "299 after reset",
    );
    expect_stop_card(
        d.decide(Some(8000), &[card(0, 299, true)], &engines, &l),
        100,
        0,
        "second 299 after 300",
    );
    // A non-display card below the limit raises no counter.
    let mut d2 = Decision::new();
    expect_none(
        d2.decide(Some(8000), &[card(0, 299, false)], &engines, &l),
        "non-display 299",
    );
    expect_none(
        d2.decide(Some(8000), &[card(0, 299, false)], &engines, &l),
        "non-display 299 again",
    );
}

/// Within one tick a card stop outranks a RAM stop: when both reach their
/// limit on the same call, the result is StopCard, not StopRam.
#[test]
fn card_stop_outranks_ram_stop_same_tick() {
    let mut d = Decision::new();
    let l = limits();
    let engines = vec![eng(100, &[0])];
    // ram 3000 twice (ram_low 2) and card 299 twice (counter 2) together.
    expect_none(
        d.decide(Some(3000), &[card(0, 299, true)], &engines, &l),
        "first low of both",
    );
    expect_stop_card(
        d.decide(Some(3000), &[card(0, 299, true)], &engines, &l),
        100,
        0,
        "tick where both RAM and card are due",
    );
}

/// An engine with gpus [0,1] is stopped by card 0.
#[test]
fn engine_with_two_gpus_stopped_by_card_zero() {
    let mut d = Decision::new();
    let l = limits();
    let engines = vec![eng(100, &[0, 1])];
    expect_none(
        d.decide(Some(8000), &[card(0, 299, true)], &engines, &l),
        "first low on card 0",
    );
    expect_stop_card(
        d.decide(Some(8000), &[card(0, 299, true)], &engines, &l),
        100,
        0,
        "second low on card 0",
    );
}

/// Pending dropped when its pid leaves engines: at due_tick the pending
/// pid is no longer in engines, the decision is None and pending is gone.
#[test]
fn pending_dropped_when_pid_leaves_engines() {
    let mut d = Decision::new();
    let l = limits();
    let engines2 = vec![eng(101, &[0]), eng(102, &[1])];
    let cards = vec![card(0, 5000, false), card(1, 5000, true)];
    expect_none(d.decide(Some(3000), &cards, &engines2, &l), "first low");
    expect_stop_ram(
        d.decide(Some(3000), &cards, &engines2, &l),
        101,
        false,
        "first stop",
    );
    assert_eq!(d.pending.as_ref().unwrap().pid_engine, 102);
    // Engine 102 leaves before due_tick; RAM stays high so no RAM stop can
    // fire meanwhile under any reading of the rule.
    let engines1 = vec![eng(101, &[0])];
    for i in 0..4 {
        expect_none(
            d.decide(Some(8000), &cards, &engines1, &l),
            &format!("after engine left #{}", i + 1),
        );
    }
    expect_none(
        d.decide(Some(8000), &cards, &engines1, &l),
        "at due_tick with pending pid gone",
    );
    assert!(d.pending.is_none(), "pending must be dropped");
}

/// A low display card that no engine uses does not hide a RAM stop: the
/// card counter reaches 2 with no engine using that card (no card stop)
/// and the RAM rule is still looked at in that tick.
#[test]
fn unused_low_card_does_not_hide_ram_stop() {
    let mut d = Decision::new();
    let l = limits();
    let engines = vec![eng(100, &[0])];
    // Card 5 is display and low, but no engine has it in gpus.
    expect_none(
        d.decide(Some(3000), &[card(5, 299, true)], &engines, &l),
        "first low ram and unused low card",
    );
    expect_stop_ram(
        d.decide(Some(3000), &[card(5, 299, true)], &engines, &l),
        100,
        false,
        "RAM stop still given with unused low card",
    );
}

/// Fault 1: order_engines must remember the last display state seen for
/// each card. Engine 100 on gpu 0 (display true), engine 200 on gpu 1
/// (display false); tick 1 with both samples and RAM low gives None;
/// tick 2 with no samples (the loop and nvidia-smi are not in step) and
/// RAM low must stop engine 200 first, not the gpu-0 engine.
#[test]
fn no_samples_tick_keeps_last_display_state() {
    let mut d = Decision::new();
    let l = limits();
    let engines = vec![eng(100, &[0]), eng(200, &[1])];
    let cards = vec![card(0, 5000, true), card(1, 5000, false)];
    expect_none(
        d.decide(Some(3000), &cards, &engines, &l),
        "tick 1: both samples, RAM low",
    );
    expect_stop_ram(
        d.decide(Some(3000), &[], &engines, &l),
        200,
        false,
        "tick 2: no samples, RAM low",
    );
    assert_eq!(
        d.pending.as_ref().map(|p| p.pid_engine),
        Some(100),
        "the display engine is the pending second"
    );
}

/// Fault 1: a sample with display false must reset the counter of that
/// card. Card 0 is display and low in ticks 1 and 2 while no engine uses
/// it; the display-false sample of tick 3 must drop its count to 0, so
/// the second engine appearing on card 0 in tick 4 (no samples that tick)
/// is not stopped by the stale count. Before the fix, tick 4 gives
/// StopCard.
#[test]
fn display_false_sample_resets_card_counter() {
    let mut d = Decision::new();
    let l = limits();
    // Ticks 1 and 2: card 0 low and display; one engine uses only card 1.
    for i in 0..2 {
        expect_none(
            d.decide(Some(8000), &[card(0, 299, true)], &[eng(100, &[1])], &l),
            &format!("tick {}: card 0 low, display", i + 1),
        );
    }
    // Tick 3: card 0 with display false must reset its counter to 0.
    expect_none(
        d.decide(Some(8000), &[card(0, 5000, false)], &[eng(100, &[1])], &l),
        "tick 3: display false sample",
    );
    // Tick 4: no samples; a second engine on card 0 must not be stopped.
    let engines = vec![eng(100, &[1]), eng(200, &[0])];
    expect_none(
        d.decide(Some(8000), &[], &engines, &l),
        "tick 4: second engine on card 0",
    );
}

/// Empty engines yields None (RAM rule and card rule both need an engine).
#[test]
fn empty_engines_yields_none() {
    let mut d = Decision::new();
    let l = limits();
    for i in 0..4 {
        expect_none(
            d.decide(Some(2900), &[card(0, 299, true)], &[], &l),
            &format!("empty engines #{}", i + 1),
        );
    }
}