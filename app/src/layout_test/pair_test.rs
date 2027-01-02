use super::*;

use crate::model_control::AgentsHomeLock;

fn build_agent_blocks_view(
    cap: Probe,
    finish: bool,
    reading_width_pref: Option<f32>,
) -> impl FnOnce(&mut Window, &mut App) -> Entity<ChatView> {
    move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // The saved reading-width preference the pair layout resolves
            // against. The sidebar is closed so the chat column spans the
            // whole window and the reading width is not clamped down by the
            // sidebar — at 960 px that leaves room for two blocks side by
            // side; layout.json cannot leak in either way.
            view.reading_width_pref = reading_width_pref;
            view.sidebar_width_pref = None;
            view.sidebar = false;
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
                if finish {
                    state.apply(crate::state::AppMsg::Event(agent_pair_step(200, "A", 0, "Write the thing", "write", false)));
                    state.apply(crate::state::AppMsg::Event(agent_pair_step(210, "B", 1, "Review the thing", "review", false)));
                }
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    }
}

/// The pair row draws side by side: A's block left of B's, the two
/// halves equal in width (a pixel of slack for rounding).
fn assert_blocks_side_by_side(a: &Bounds<Pixels>, b: &Bounds<Pixels>) {
    assert!(
        a.origin.x + a.size.width <= b.origin.x + px(1.),
        "agent A's block is not left of agent B's: A {a:?}, B {b:?}"
    );
    assert!(
        (f32::from(a.size.width) - f32::from(b.size.width)).abs() <= 1.,
        "the paired blocks are not equal in width: A {a:?}, B {b:?}"
    );
}

/// Two running agent blocks are both visible in the normal window: the
/// pair draws side by side — A's block left of B's, equal widths — with
/// nothing out of the window.
#[gpui_kit::test]
async fn two_running_agent_blocks_are_both_visible(cx: &mut TestAppContext) {
    let capture = probe();
    open_draw_and_check(cx, build_agent_blocks_view(capture.clone(), false, None)).await;
    assert_regions_inside_window(&capture);
    let bounds = capture.borrow();
    let a = bounds.get("agent-step-0").expect("agent A's block was never drawn");
    let b = bounds.get("agent-step-1").expect("agent B's block was never drawn");
    assert_blocks_side_by_side(a, b);
}

/// Two open steps fed by `feed_two_running_agent_steps` draw side by
/// side in the wide column: A's "agent-step" bounds left of B's, equal
/// widths, inside the window, and the pair wrapper carries its probe.
#[gpui_kit::test]
async fn pair_blocks_draw_side_by_side_when_the_column_is_wide(cx: &mut TestAppContext) {
    let capture = probe();
    open_draw_and_check(cx, build_agent_blocks_view(capture.clone(), false, None)).await;
    assert_regions_inside_window(&capture);
    let bounds = capture.borrow();
    let a = bounds.get("agent-step-0").expect("agent A's block was never drawn");
    let b = bounds.get("agent-step-1").expect("agent B's block was never drawn");
    assert_blocks_side_by_side(a, b);
    for (name, r) in [("A", a), ("B", b)] {
        assert!(
            r.origin.x >= px(0.) && r.origin.x + r.size.width <= px(WIDTH),
            "agent {name}'s block is outside the window horizontally: {r:?}"
        );
    }
    assert!(
        bounds.contains_key("agent-pair-0-1"),
        "the pair wrapper probe agent-pair-0-1 was never drawn; captured: {:?}",
        bounds.keys().collect::<Vec<_>>()
    );
}

/// With the reading width at the narrow end (`READING_WIDTH_MIN`) the
/// pair does not fit side by side and stacks in one row: A's block above
/// B's, sharing the left edge.
#[gpui_kit::test]
async fn pair_blocks_stack_when_the_column_is_narrow(cx: &mut TestAppContext) {
    let capture = probe();
    open_draw_and_check(
        cx,
        build_agent_blocks_view(capture.clone(), false, Some(crate::theme::READING_WIDTH_MIN)),
    )
    .await;
    assert_regions_inside_window(&capture);
    let bounds = capture.borrow();
    let a = bounds.get("agent-step-0").expect("agent A's block was never drawn");
    let b = bounds.get("agent-step-1").expect("agent B's block was never drawn");
    assert!(
        b.origin.y >= a.origin.y + a.size.height - px(1.),
        "agent A's block is not above agent B's: A {a:?}, B {b:?}"
    );
    assert!(
        (f32::from(a.origin.x) - f32::from(b.origin.x)).abs() <= 1.,
        "the stacked blocks do not share a left edge: A {a:?}, B {b:?}"
    );
}

/// Three adjacent open steps — A runs, the person hand-opens A's block,
/// B runs, then A retries (the retry closes A's first step, but the
/// hand-opened mark keeps it open). The pair is the two current steps:
/// A's retry (item 2) and B (item 1), so the pair row draws at item 2,
/// the row of item 1 is hidden and item 0 draws alone. Every agent step
/// draws, and no block is drawn by two pair rows.
#[gpui_kit::test]
async fn three_adjacent_open_steps_draw_each_block_once(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view.sidebar = false;
            {
                let state = view.active_state_mut().unwrap();
                state.apply(crate::state::AppMsg::Event(agent_pair_step(100, "A", 0, "one", "write", true)));
                state.apply(crate::state::AppMsg::Event(agent_pair_step(110, "B", 1, "two", "review", true)));
                state.toggle_agent_step(0); // the person opens A's block by hand
                state.apply(crate::state::AppMsg::Event(agent_pair_step(120, "A", 0, "three", "write", true))); // A retries
            }
            view.scroller.update(cx, |s, cx| s.append(3, cx));
            view
        })
    })
    .await;
    assert_regions_inside_window(&capture);
    let bounds = capture.borrow();
    for i in 0..3 {
        assert!(
            bounds.contains_key(&format!("agent-step-{i}")),
            "agent step {i} was never drawn; captured: {:?}",
            bounds.keys().collect::<Vec<_>>()
        );
    }
    let mut drawn_by: HashMap<usize, usize> = HashMap::new();
    for key in bounds.keys() {
        if let Some(rest) = key.strip_prefix("agent-pair-") {
            let (a, b) = rest.split_once('-').expect("pair key has a dash");
            let first: usize = a.parse().expect("pair first index");
            let second: usize = b.parse().expect("pair second index");
            for &i in &[first, second] {
                *drawn_by.entry(i).or_insert(0) += 1;
            }
        }
    }
    for (step, count) in &drawn_by {
        assert!(
            *count <= 1,
            "agent step {step} is drawn by {count} pair rows ({drawn_by:?}) — a block must be drawn exactly once"
        );
    }
    // The pair of the two current steps: A's retry (item 2) and B
    // (item 1) — A first — not the adjacent items 0 and 1.
    assert!(
        bounds.contains_key("agent-pair-2-1"),
        "the pair of the two current steps was not drawn; captured: {:?}",
        bounds.keys().collect::<Vec<_>>()
    );
    assert!(
        !bounds.contains_key("agent-pair-0-1"),
        "the finished, hand-opened first step must not pair; captured: {:?}",
        bounds.keys().collect::<Vec<_>>()
    );
}

/// The pair is the two current steps, wherever they sit in the list:
/// A's running write (item 0) and B's running write (item 3), with a
/// finished review (item 1) and a finished join (item 2) between them,
/// draw side by side in the row of the later one — A on the left — and
/// each block draws once: the two finished steps draw alone and no
/// second pair row exists.
#[gpui_kit::test]
async fn a_pair_of_steps_apart_draws_side_by_side(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view.sidebar = false;
            {
                let state = view.active_state_mut().unwrap();
                state.apply(crate::state::AppMsg::Event(agent_pair_step(100, "A", 1, "one", "write", true)));
                state.apply(crate::state::AppMsg::Event(agent_pair_step(110, "B", 0, "zero", "review", true)));
                state.apply(crate::state::AppMsg::Event(agent_pair_step(120, "B", 0, "zero", "review", false)));
                state.apply(crate::state::AppMsg::Event(agent_pair_step(130, "A", 0, "zero", "join", true)));
                state.apply(crate::state::AppMsg::Event(agent_pair_step(140, "A", 0, "zero", "join", false)));
                state.apply(crate::state::AppMsg::Event(agent_pair_step(150, "B", 2, "two", "write", true)));
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(4, cx));
            view
        })
    })
    .await;
    assert_regions_inside_window(&capture);
    let bounds = capture.borrow();
    let a = bounds.get("agent-step-0").expect("A's block was never drawn");
    let b = bounds.get("agent-step-3").expect("B's block was never drawn");
    assert_blocks_side_by_side(a, b);
    // The finished review and the finished join draw alone…
    for i in [1, 2] {
        assert!(
            bounds.contains_key(&format!("agent-step-{i}")),
            "agent step {i} was never drawn; captured: {:?}",
            bounds.keys().collect::<Vec<_>>()
        );
    }
    // …and the pair row is the one at the later item, A first.
    assert!(
        bounds.contains_key("agent-pair-0-3"),
        "the pair of the two current steps was not drawn; captured: {:?}",
        bounds.keys().collect::<Vec<_>>()
    );
    for key in bounds.keys() {
        if let Some(rest) = key.strip_prefix("agent-pair-") {
            assert_eq!(
                rest, "0-3",
                "a second pair row was drawn ({key}) — a block must be drawn exactly once"
            );
        }
    }
}

/// A finished agent step folds to its one line: the header is one
/// line high and no inner row is drawn.
#[gpui_kit::test]
async fn a_finished_agent_step_is_one_line_high(cx: &mut TestAppContext) {
    let capture = probe();
    open_draw_and_check(cx, build_agent_blocks_view(capture.clone(), true, None)).await;
    let bounds = capture.borrow();
    let header = bounds.get("agent-step-0").expect("the finished step's header was never drawn");
    assert!(
        f32::from(header.size.height) <= 30.0,
        "the finished step's header is {} px tall, over one line",
        f32::from(header.size.height)
    );
    assert!(
        !bounds.contains_key("agent-row-0-1"),
        "a finished, folded step drew its inner tool row"
    );
}

/// The dock's bounds figures, as the existing dock tests assert them: the
/// dock 216 px tall; the gauge a 200 x 200 box fully inside the SPEED cell;
/// the cells reaching the dock's edges — SPEED at the right and bottom
/// edges, the CONTEXT part at the left and bottom edges, together spanning
/// the dock's width. `label` marks the case in the failure messages.
fn assert_dock_bounds(bounds: &HashMap<String, Bounds<Pixels>>, label: &str) {
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}` ({label})"))
    };
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;
    let dock = get("dock");
    let speed = get("cell-speed");
    let footer = get("footer");
    let gauge = get("speed-gauge");
    // The dock is 216 px tall (the gives: "the dock keeps its 216 px
    // height and the gauge its 200 x 200").
    assert!(
        near(f32::from(dock.size.height), 216.),
        "the dock is not 216 px tall ({label}): {dock:?}"
    );
    // The gauge is a 200 x 200 box, fully inside the SPEED cell.
    assert!(
        near(f32::from(gauge.size.width), 200.) && near(f32::from(gauge.size.height), 200.),
        "the gauge is not 200 x 200 ({label}): {gauge:?}"
    );
    assert!(
        f32::from(gauge.origin.x) >= f32::from(speed.origin.x)
            && f32::from(gauge.origin.y) >= f32::from(speed.origin.y)
            && f32::from(gauge.origin.x) + f32::from(gauge.size.width)
                <= f32::from(speed.origin.x) + f32::from(speed.size.width)
            && f32::from(gauge.origin.y) + f32::from(gauge.size.height)
                <= f32::from(speed.origin.y) + f32::from(speed.size.height),
        "the gauge is not fully inside the SPEED cell ({label}): {gauge:?} vs {speed:?}"
    );
    // The cells reach the dock's edges, as the existing dock tests assert.
    assert!(
        near(
            f32::from(speed.origin.x) + f32::from(speed.size.width),
            f32::from(dock.origin.x) + f32::from(dock.size.width)
        ),
        "SPEED does not reach the dock's right edge ({label}): {speed:?} vs dock {dock:?}"
    );
    assert!(
        near(
            f32::from(speed.origin.y) + f32::from(speed.size.height),
            f32::from(dock.origin.y) + f32::from(dock.size.height)
        ),
        "SPEED does not reach the dock's bottom edge ({label}): {speed:?} vs dock {dock:?}"
    );
    assert!(
        near(f32::from(footer.origin.x), f32::from(dock.origin.x)),
        "the CONTEXT part is not at the dock's left edge ({label}): {footer:?} vs dock {dock:?}"
    );
    assert!(
        near(
            f32::from(footer.origin.y) + f32::from(footer.size.height),
            f32::from(dock.origin.y) + f32::from(dock.size.height)
        ),
        "the CONTEXT part does not reach the dock's bottom edge ({label}): {footer:?} vs dock {dock:?}"
    );
    assert!(
        near(
            f32::from(footer.origin.x) + f32::from(footer.size.width) + 1.,
            f32::from(speed.origin.x)
        ),
        "the parts do not span the dock's width ({label}): {footer:?} vs SPEED {speed:?}"
    );
}

/// The dock with two agents keeps its bounds: the request promises the
/// dock keeps its 216 px height and the gauge its 200 x 200 during a
/// two-agent turn — two open pair steps fed through
/// `feed_two_running_agent_steps` in the wide dock (1700x800), one frame,
/// the dock still 216 px tall, the gauge 200 x 200 inside the SPEED cell,
/// the cells reaching the dock's edges.
#[gpui_kit::test]
async fn dock_with_two_agents_keeps_its_bounds(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // Defaults, so the saved layout.json cannot leak in.
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    assert_dock_bounds(&bounds, "two agents");
}

/// The dock with one agent keeps its bounds: "with one agent the window is
/// identical to today" — one agent, no pair, the same figures the existing
/// dock tests assert: the dock 216 px tall, the gauge 200 x 200 inside the
/// SPEED cell, the cells reaching the dock's edges.
#[gpui_kit::test]
async fn dock_with_one_agent_keeps_its_bounds(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // Defaults, so the saved layout.json cannot leak in.
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view.active_state_mut().unwrap().items.push(Item {
                kind: ItemKind::User,
                text: "hola".into(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            });
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    assert_dock_bounds(&bounds, "one agent");
}

/// The dock task: a two-agent turn with only A working — B never had a
/// step — draws both agents from the start inside the SPEED cell: the NOW
/// column carries both letters, A's and B's (B waits), and both blocks sit
/// within the cell's bounds. (The old layout's "speed" join rows are gone;
/// the NOW blocks replace them.)
#[gpui_kit::test]
async fn two_agent_dock_with_only_a_working_draws_both_letters_inside_the_cell(
    cx: &mut TestAppContext,
) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // Defaults, so the saved layout.json cannot leak in.
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                // Only A works: A's write step runs, B never had one.
                state.apply(crate::state::AppMsg::Event(agent_pair_step(
                    100,
                    "A",
                    0,
                    "Write the thing",
                    "write",
                    true,
                )));
                state.apply_agent_delta(
                    "A",
                    Some(0),
                    1,
                    "text",
                    "Working on the thing.",
                    Instant::now(),
                );
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    let cell = get("cell-speed");
    for letter in ["cell-speed-now-a-block", "cell-speed-now-b-block"] {
        let b = get(letter);
        assert!(
            f32::from(b.origin.x) >= f32::from(cell.origin.x)
                && f32::from(b.origin.y) >= f32::from(cell.origin.y)
                && f32::from(b.origin.x) + f32::from(b.size.width)
                    <= f32::from(cell.origin.x) + f32::from(cell.size.width)
                && f32::from(b.origin.y) + f32::from(b.size.height)
                    <= f32::from(cell.origin.y) + f32::from(cell.size.height),
            "{letter} is not inside the SPEED cell: {b:?} vs {cell:?}"
        );
    }
}

/// The two-agent wide dock stays from the first agent step of a turn
/// until the next turn starts: between two steps of the turn (the
/// clocks keep it, the idle agent waits) and after `turn/end` (the
/// memory keeps it) the NOW blocks are still drawn; the next
/// `turn/start` removes them.
#[gpui_kit::test]
async fn the_two_agent_dock_stays_between_steps_and_after_the_end(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // Defaults, so the saved layout.json cannot leak in.
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                state.apply(crate::state::AppMsg::Event(agent_pair_env(
                    100,
                    "turn/start",
                    serde_json::json!({ "turn": 1 }),
                )));
                // A's write step runs, with a context the memory keeps.
                state.apply(crate::state::AppMsg::Event(agent_pair_step(
                    200,
                    "A",
                    0,
                    "Write the thing",
                    "write",
                    true,
                )));
                let a = state.agent_step_mut(0).unwrap();
                a.inner.context_parts = Some(ContextParts {
                    files: 300,
                    thinking: 50,
                    actions: 30,
                    yours: 10,
                    notes: 0,
                    rules: 10,
                    compact_at: 900,
                    window: 1000,
                });
                a.inner.context_tokens = Some(400);
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;
    let draw = |cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    };
    let feed = |cx: &mut TestAppContext, event: serde_json::Value| {
        cx.update(|app| {
            view.update(app, |view, _| {
                view.active_state_mut()
                    .unwrap()
                    .apply(crate::state::AppMsg::Event(event));
            });
        });
    };
    let now_blocks = || {
        let bounds = capture.borrow();
        bounds.contains_key("cell-speed-now-a-block")
            || bounds.contains_key("cell-speed-now-b-block")
    };
    // The first frame: the dock draws while A's step runs.
    draw(cx, handle);
    assert!(now_blocks(), "the dock did not draw while A's step runs");
    // A's step ends, the same turn: between the steps the dock stays.
    feed(cx, agent_pair_step(300, "A", 0, "Write the thing", "write", false));
    draw(cx, handle);
    assert!(now_blocks(), "the dock did not stay between the two steps");
    // The turn ends: the dock still draws — the memory keeps it.
    feed(
        cx,
        agent_pair_env(
            400,
            "turn/end",
            serde_json::json!({ "reason": { "kind": "completed" } }),
        ),
    );
    draw(cx, handle);
    assert!(now_blocks(), "the dock did not stay after the turn ended");
    // The next turn starts: the dock is gone.
    capture.borrow_mut().clear();
    feed(cx, agent_pair_env(500, "turn/start", serde_json::json!({ "turn": 2 })));
    draw(cx, handle);
    assert!(!now_blocks(), "the dock stayed into the next turn");
}

/// A one-agent turn draws no dock: no pair step ever, so the clocks and
/// the memory stay empty and the gate never opens — the SPEED cell keeps
/// today's rows, no NOW blocks.
#[gpui_kit::test]
async fn a_one_agent_turn_draws_no_dock(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // Defaults, so the saved layout.json cannot leak in.
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                state.apply(crate::state::AppMsg::Event(agent_pair_env(
                    100,
                    "turn/start",
                    serde_json::json!({ "turn": 1 }),
                )));
                state.apply(crate::state::AppMsg::Event(agent_pair_env(
                    200,
                    "assistant/message",
                    serde_json::json!({ "message": { "content": [
                        { "type": "text", "text": "one" }
                    ] } }),
                )));
                state.apply(crate::state::AppMsg::Event(agent_pair_env(
                    300,
                    "turn/end",
                    serde_json::json!({ "reason": { "kind": "completed" } }),
                )));
            }
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    assert!(
        !bounds.contains_key("cell-speed-now-a-block")
            && !bounds.contains_key("cell-speed-now-b-block"),
        "a one-agent turn drew the two-agent dock"
    );
}

/// The two-agent wide dock with the longest texts, at 1000 px and 1700 px
/// of window width: A carries a pending approval — the longest word,
/// "asks you" — its now clock is set back so its time reads "59m 59s", a
/// rate sample feeds the average 400, A's context tokens fill the window —
/// the percent reads "100%" — and a task list of twelve joined feeds the
/// task line ("12/12"). Nothing is cut, nothing overlaps and everything
/// stays inside its cell; both context bars are 26 px tall and share their
/// left and right edges; the empty text box is one line; the dock keeps its
/// 216 px; the gauge's phase time is not drawn — each agent shows its own —
/// and the lamp stays.
#[gpui_kit::test]
async fn two_agent_dock_zones_stay_inside_their_cells_with_longest_texts(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                // Defaults, so the saved layout.json cannot leak in.
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    feed_two_running_agent_steps(state);
                    // Tool call time piece 3: B's word carries its running
                    // tool call's own time — the fixture's call time
                    // (1000, 1970) would give an absurd word, so the call
                    // starts 30 s before now: "tool 30 s".
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    let tool = state
                        .agent_step_mut(1)
                        .unwrap()
                        .inner
                        .items
                        .iter_mut()
                        .find_map(|item| item.tool.as_mut())
                        .expect("B's step carries the tool row");
                    tool.started_at = Some(now_ms.saturating_sub(30_000));
                    // A pending approval of A — the longest word, "asks you".
                    // The approval/request frame puts its card in the main
                    // list, not in the step's inner session.
                    state.apply(crate::state::AppMsg::ApprovalRequest {
                        id: 1,
                        params: serde_json::json!({
                            "toolName": "bash", "target": "ls", "mode": "sandbox",
                            "justification": "need it", "rule": "defer.x", "agent": "A",
                        }),
                    });
                    // A rate sample so the average is 400, not a dash.
                    state
                        .agent_step_mut(0)
                        .unwrap()
                        .inner
                        .note_rate(400, Duration::from_millis(1000));
                    // A's context at the window's full share — the percent
                    // reads "100%" — B's at half.
                    let parts = ContextParts {
                        files: 400,
                        thinking: 200,
                        actions: 200,
                        yours: 100,
                        notes: 0,
                        rules: 50,
                        compact_at: 900,
                        window: 1000,
                    };
                    {
                        let a = state.agent_step_mut(0).unwrap();
                        a.inner.context_parts = Some(parts);
                        a.inner.context_tokens = Some(1000);
                    }
                    {
                        let b = state.agent_step_mut(1).unwrap();
                        b.inner.context_parts = Some(parts);
                        b.inner.context_tokens = Some(500);
                    }
                    // A task list of twelve, all joined — "12/12".
                    state.todos = Some(
                        (0..12)
                            .map(|_| TodoEntry {
                                content: "one".into(),
                                status: TodoStatus::Completed,
                            })
                            .collect(),
                    );
                }
                seed_agent_text_states(&mut view, cx);
                view.scroller.update(cx, |s, cx| s.append(2, cx));
                view
            })
        })
        .await;
        // The now clock: back it 59m 59s so A's time reads "59m 59s" — the
        // clock was created by the first draw.
        cx.update(|app| {
            view.update(app, |view, _| {
                let state = view.active_state_mut().unwrap();
                if let Some(clock) = state.pair_now_clocks.get_mut("A") {
                    clock.start = Instant::now() - Duration::from_secs(59 * 60 + 59);
                }
            });
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let bounds = capture.borrow();
        let get = |name: &str| -> Bounds<Pixels> {
            bounds
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let near = |a: f32, b: f32| (a - b).abs() <= 1.;
        let inside = |el: Bounds<Pixels>, cell: Bounds<Pixels>, name: &str| {
            assert!(
                f32::from(el.origin.x) >= f32::from(cell.origin.x)
                    && f32::from(el.origin.y) >= f32::from(cell.origin.y)
                    && f32::from(el.origin.x) + f32::from(el.size.width)
                        <= f32::from(cell.origin.x) + f32::from(cell.size.width)
                    && f32::from(el.origin.y) + f32::from(el.size.height)
                        <= f32::from(cell.origin.y) + f32::from(cell.size.height),
                "{name} is not inside its cell at {width}: {el:?} vs {cell:?}"
            );
        };
        // No overlap: the left element's right edge stays before the right
        // element's left edge.
        let no_overlap = |left: Bounds<Pixels>, right: Bounds<Pixels>, name: &str| {
            assert!(
                f32::from(left.origin.x) + f32::from(left.size.width)
                    <= f32::from(right.origin.x) + 0.5,
                "{name} overlaps at {width}: {left:?} vs {right:?}"
            );
        };
        // The dock keeps its 216 px and the empty text box is one line.
        let dock = get("dock");
        assert!(
            near(f32::from(dock.size.height), 216.),
            "the dock is not 216 px tall at {width}: {dock:?}"
        );
        let text_box = get("text-box");
        assert!(
            near(f32::from(text_box.size.height), 48.),
            "the empty text box is not one line at {width}: {text_box:?}"
        );
        // The CONTEXT cell: the letters, bars and percents inside, no
        // overlap in the row — letter, bar, percent.
        let context = get("cell-context");
        inside(get("cell-context-header"), context, "cell-context-header");
        for key in ["a", "b"] {
            let row = get(&format!("cell-context-{key}-row"));
            let letter = get(&format!("cell-context-{key}-letter"));
            let bar = get(&format!("cell-context-{key}-bar"));
            let pct = get(&format!("cell-context-{key}-pct"));
            inside(row, context, &format!("cell-context-{key}-row"));
            inside(letter, row, &format!("cell-context-{key}-letter"));
            inside(bar, row, &format!("cell-context-{key}-bar"));
            inside(pct, row, &format!("cell-context-{key}-pct"));
            no_overlap(letter, bar, &format!("cell-context-{key}-letter/bar"));
            no_overlap(bar, pct, &format!("cell-context-{key}-bar/pct"));
            // The bar: 26 px tall, the limit mark as tall as the bar.
            assert!(
                near(f32::from(bar.size.height), 26.),
                "the {key} bar is not 26 px tall at {width}: {bar:?}"
            );
            assert!(
                near(
                    f32::from(get(&format!("cell-context-{key}-mark")).size.height),
                    26.
                ),
                "the {key} mark is not 26 px tall at {width}"
            );
        }
        // Both bars start and end at the same x.
        let bar_a = get("cell-context-a-bar");
        let bar_b = get("cell-context-b-bar");
        assert!(
            near(f32::from(bar_a.origin.x), f32::from(bar_b.origin.x)),
            "the bars do not share their left edge at {width}: {bar_a:?} vs {bar_b:?}"
        );
        assert!(
            near(
                f32::from(bar_a.origin.x) + f32::from(bar_a.size.width),
                f32::from(bar_b.origin.x) + f32::from(bar_b.size.width)
            ),
            "the bars do not share their right edge at {width}: {bar_a:?} vs {bar_b:?}"
        );
        // The SPEED cell: the title, both blocks and the task line inside;
        // in each block no overlap — letter/average, word/time; the task
        // label before its value; the longest texts draw at their size.
        let speed = get("cell-speed");
        inside(get("cell-speed-title"), speed, "cell-speed-title");
        for key in ["a", "b"] {
            let block = get(&format!("cell-speed-now-{key}-block"));
            let letter = get(&format!("cell-speed-now-{key}-letter"));
            let avg = get(&format!("cell-speed-now-{key}-avg"));
            let word = get(&format!("cell-speed-now-{key}-word"));
            let time = get(&format!("cell-speed-now-{key}-time"));
            inside(block, speed, &format!("cell-speed-now-{key}-block"));
            inside(letter, block, &format!("cell-speed-now-{key}-letter"));
            inside(avg, block, &format!("cell-speed-now-{key}-avg"));
            inside(word, block, &format!("cell-speed-now-{key}-word"));
            inside(time, block, &format!("cell-speed-now-{key}-time"));
            no_overlap(letter, avg, &format!("cell-speed-now-{key}-letter/avg"));
            no_overlap(word, time, &format!("cell-speed-now-{key}-word/time"));
        }
        // A's longest texts: "asks you", "59m 59s", the average 400.
        assert!(
            f32::from(get("cell-speed-now-a-word").size.width) >= 80.,
            "A's word is not \"asks you\" at {width}"
        );
        assert!(
            f32::from(get("cell-speed-now-a-time").size.width) >= 60.,
            "A's time is not \"59m 59s\" at {width}"
        );
        assert!(
            f32::from(get("cell-speed-now-a-avg").size.width) >= 70.,
            "A's average is not 400 at {width}"
        );
        let tasks_row = get("cell-speed-tasks-row");
        let tasks_label = get("cell-speed-tasks-label");
        let tasks_value = get("cell-speed-tasks-value");
        inside(tasks_row, speed, "cell-speed-tasks-row");
        // The value — "12/12" — overflows the 166 px column with the label;
        // it stays inside the cell and nothing is cut.
        assert!(
            f32::from(tasks_value.origin.x) + f32::from(tasks_value.size.width)
                <= f32::from(speed.origin.x) + f32::from(speed.size.width),
            "the tasks value is cut at {width}: {tasks_value:?} vs {speed:?}"
        );
        assert!(
            f32::from(tasks_value.size.width) >= 50.,
            "the tasks value is not \"12/12\" at {width}: {tasks_value:?}"
        );
        no_overlap(tasks_label, tasks_value, "tasks label/value");
        // The gauge's phase time is not drawn while two agents are open;
        // the lamp stays.
        assert!(
            !bounds.contains_key("cell-speed-time"),
            "the phase time is drawn at {width} while two agents are open"
        );
        assert!(
            bounds.contains_key("cell-speed-lamp"),
            "the lamp is not drawn at {width}"
        );
    }
}

/// The two-agent wide dock with B writing piece 0 and A working ahead on
/// it, at 1000 px and 1700 px of window width: A's zone shows "ahead" in
/// place of the waiting text and B's zone its own word; every text stays
/// inside its cell, nothing overlaps and the dock keeps its 216 px.
#[gpui_kit::test]
async fn the_dock_with_b_writing_and_a_working_ahead_keeps_every_text_inside(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                // Defaults, so the saved layout.json cannot leak in.
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    // B writes piece 0; A works ahead on it.
                    state.apply(crate::state::AppMsg::Event(agent_pair_step(100, "B", 0, "one", "write", true)));
                    state.apply(crate::state::AppMsg::Event(agent_pair_step(110, "A", 0, "one", "ahead", true)));
                }
                seed_agent_text_states(&mut view, cx);
                view.scroller.update(cx, |s, cx| s.append(2, cx));
                view
            })
        })
        .await;
        // The words of the two zones, from the state: A "ahead" in place
        // of the waiting text, B its own word. B's live deltas go in
        // here, 300 ms into the past of the assertion's now — the live
        // rate needs a 200 ms span inside its 1000 ms window.
        cx.update(|app| {
            view.update(app, |view, _| {
                let state = view.active_state_mut().unwrap();
                let now = Instant::now();
                let t0 = now - Duration::from_millis(300);
                state.apply_agent_delta("B", Some(0), 1, "text", "Writing", t0);
                state.apply_agent_delta("B", Some(0), 1, "text", " the piece.", now);
                assert_eq!(crate::pair_state::agent_now_word(state, "A", now), "ahead");
                assert_eq!(crate::pair_state::agent_now_word(state, "B", now), "writes");
            });
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let bounds = capture.borrow();
        let get = |name: &str| -> Bounds<Pixels> {
            bounds
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let inside = |el: Bounds<Pixels>, cell: Bounds<Pixels>, name: &str| {
            assert!(
                f32::from(el.origin.x) >= f32::from(cell.origin.x)
                    && f32::from(el.origin.y) >= f32::from(cell.origin.y)
                    && f32::from(el.origin.x) + f32::from(el.size.width)
                        <= f32::from(cell.origin.x) + f32::from(cell.size.width)
                    && f32::from(el.origin.y) + f32::from(el.size.height)
                        <= f32::from(cell.origin.y) + f32::from(cell.size.height),
                "{name} is not inside its cell at {width}: {el:?} vs {cell:?}"
            );
        };
        let no_overlap = |left: Bounds<Pixels>, right: Bounds<Pixels>, name: &str| {
            assert!(
                f32::from(left.origin.x) + f32::from(left.size.width)
                    <= f32::from(right.origin.x) + 0.5,
                "{name} overlaps at {width}: {left:?} vs {right:?}"
            );
        };
        // The dock keeps its 216 px.
        let dock = get("dock");
        assert!(
            (f32::from(dock.size.height) - 216.).abs() <= 1.,
            "the dock is not 216 px tall at {width}: {dock:?}"
        );
        // The CONTEXT cell: the letters, bars and percents inside, no
        // overlap in the row.
        let context = get("cell-context");
        inside(get("cell-context-header"), context, "cell-context-header");
        for key in ["a", "b"] {
            let row = get(&format!("cell-context-{key}-row"));
            let letter = get(&format!("cell-context-{key}-letter"));
            let bar = get(&format!("cell-context-{key}-bar"));
            let pct = get(&format!("cell-context-{key}-pct"));
            inside(row, context, &format!("cell-context-{key}-row"));
            inside(letter, row, &format!("cell-context-{key}-letter"));
            inside(bar, row, &format!("cell-context-{key}-bar"));
            inside(pct, row, &format!("cell-context-{key}-pct"));
            no_overlap(letter, bar, &format!("cell-context-{key}-letter/bar"));
            no_overlap(bar, pct, &format!("cell-context-{key}-bar/pct"));
        }
        // The SPEED cell: both blocks inside, no overlap — letter/average,
        // word/time.
        let speed = get("cell-speed");
        inside(get("cell-speed-title"), speed, "cell-speed-title");
        for key in ["a", "b"] {
            let block = get(&format!("cell-speed-now-{key}-block"));
            let letter = get(&format!("cell-speed-now-{key}-letter"));
            let avg = get(&format!("cell-speed-now-{key}-avg"));
            let word = get(&format!("cell-speed-now-{key}-word"));
            let time = get(&format!("cell-speed-now-{key}-time"));
            inside(block, speed, &format!("cell-speed-now-{key}-block"));
            inside(letter, block, &format!("cell-speed-now-{key}-letter"));
            inside(avg, block, &format!("cell-speed-now-{key}-avg"));
            inside(word, block, &format!("cell-speed-now-{key}-word"));
            inside(time, block, &format!("cell-speed-now-{key}-time"));
            no_overlap(letter, avg, &format!("cell-speed-now-{key}-letter/avg"));
            no_overlap(word, time, &format!("cell-speed-now-{key}-word/time"));
        }
        // A's word is drawn ("ahead"), not a dash: it has width.
        assert!(
            f32::from(get("cell-speed-now-a-word").size.width) >= 30.,
            "A's word is not drawn at {width}"
        );
        // The task line inside, label before value.
        let tasks_row = get("cell-speed-tasks-row");
        let tasks_label = get("cell-speed-tasks-label");
        let tasks_value = get("cell-speed-tasks-value");
        inside(tasks_row, speed, "cell-speed-tasks-row");
        no_overlap(tasks_label, tasks_value, "tasks label/value");
    }
}

/// The two-agent switch on the wire (Juan 2026-12-29): the number is the
/// window's — every session uses it — and a prompt on 2 carries
/// `"agents": 2`, while a prompt on 1 is the one of today, the key absent.
/// The test sets the number directly: the switch itself mounts the engines
/// now, and no test runs a real script.
#[gpui_kit::test]
async fn the_two_agent_switch_rides_the_prompt(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-agents-wire.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&rec);
    let client = spawn_fake_sidebar_server(rec.display().to_string().as_str(), None, true);

    let slot: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
    let s = slot.clone();
    let capture = probe();
    let cap = capture.clone();
    let (handle, _content) = cx
        .update(move |cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(WIDTH), px(HEIGHT)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    let view = cx.new(|cx| {
                        ChatView::new(window, cx, Some(client), CWD.into(), cap.clone())
                    });
                    *s.borrow_mut() = Some(view.clone());
                    view
                },
            )
        })
        .await
        .expect("open test window");
    let view = slot.borrow().as_ref().expect("the view was never built").clone();

    // The client's initialize answer sets `initialized`; without it `send`
    // returns early.
    pump_view_until(cx, &view, "the initialize answer", |v| v.initialized);

    // The window on 2: the prompt carries the field.
    cx.update(|app| view.update(app, |v, _| v.agents = 2));
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("dos", window, cx));
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            v.send(&text, window, cx);
        });
    })
    .unwrap();
    pump_view_until(cx, &view, "the two-agent prompt", |_v| {
        std::fs::read_to_string(&rec).is_ok_and(|f| {
            f.contains("session/prompt") && f.contains("\"agents\":2")
        })
    });

    // Back to 1: the prompt is the one of today, the key absent. The count
    // cannot change while the turn runs: wait for the end first.
    pump_view_until(cx, &view, "the two-agent turn end", |v| {
        v.active
            .as_ref()
            .and_then(|id| v.sessions.get(id))
            .is_some_and(|c| !c.running)
    });
    cx.update(|app| view.update(app, |v, _| v.agents = 1));
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("uno", window, cx));
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            v.send(&text, window, cx);
        });
    })
    .unwrap();
    pump_view_until(cx, &view, "the one-agent prompt", |_v| {
        std::fs::read_to_string(&rec)
            .is_ok_and(|f| f.matches("session/prompt").count() == 2)
    });
    let frames = std::fs::read_to_string(&rec).expect("the record file");
    let prompts: Vec<&str> = frames
        .lines()
        .filter(|l| l.contains("session/prompt"))
        .collect();
    assert_eq!(prompts.len(), 2, "the prompts did not go out: {frames}");
    assert!(
        prompts[0].contains("\"agents\":2"),
        "the two-agent prompt lacks the field: {}",
        prompts[0]
    );
    assert!(
        !prompts[1].contains("agents"),
        "the one-agent prompt is not the one of today: {}",
        prompts[1]
    );

    leak_client(cx, &view);
}

/// A fake engine folder for the agents change (Juan 2026-12-29):
/// `bin/chao`, `bin/manifiestate_rust` — a link to
/// `tools/manifiestate_rust`, like the real `~/bin` — and
/// `tools/manifiestate_two`. Every script appends its line to `order`, so
/// the test reads the order of the runs; the fake rust prints the ready
/// line and sleeps (its group ends at the ready line), the fake two exits
/// 0. Hands back the folder and the order file.
fn fake_engine_folder(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "dsh-rs-agents-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(dir.join("bin")).expect("the fake bin is made");
    std::fs::create_dir_all(dir.join("tools")).expect("the fake tools is made");
    let order = dir.join("order");
    let write = |path: std::path::PathBuf, body: &str| {
        std::fs::write(&path, body).expect("the fake script is written");
        let mut perms = std::fs::metadata(&path)
            .expect("the fake script's metadata")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("the exec bit is set");
    };
    write(
        dir.join("bin/chao"),
        &format!("#!/bin/sh\necho chao >> {}\n", order.display()),
    );
    write(
        dir.join("tools/manifiestate_rust"),
        &format!(
            "#!/bin/sh\necho \"rust GPU=${{ENGINE_GPU}} FOLLOW=${{ENGINE_FOLLOW}}\" >> {}\necho \"Qwen4 ready on :8094 (pid 1)\"\nsleep 30\n",
            order.display()
        ),
    );
    write(
        dir.join("tools/manifiestate_two"),
        &format!(
            "#!/bin/sh\necho two >> {}\necho \"GPU 0: Qwen4 ready on :8094 (pid 1)\"\necho \"GPU 1: Qwen4 ready on :8095 (pid 2)\"\nexit 0\n",
            order.display()
        ),
    );
    std::os::unix::fs::symlink(
        dir.join("tools/manifiestate_rust"),
        dir.join("bin/manifiestate_rust"),
    )
    .expect("the fake link is made");
    (dir, order)
}

/// The agents change (Juan 2026-12-29), 1 to 2: choosing 2 stops what is
/// mounted (`chao`) first and then starts `manifiestate_two`, as one
/// action. The scripts are the fakes of [`fake_engine_folder`], pointed at
/// by the home override — no real script ever runs.
#[gpui_kit::test]
async fn the_agents_change_from_1_to_2_stops_then_starts_two(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_engine_folder("one-to-two");
    let _home = crate::model_control::HomeOverride::set(&dir);
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    cx.update(|app| view.update(app, |v, cx| v.set_agents(2, cx)));
    pump_view_until(cx, &view, "the 1-to-2 change", |v| {
        let _ = v;
        std::fs::read_to_string(&order).is_ok_and(|f| f.lines().count() >= 2)
    });
    let lines: Vec<String> = std::fs::read_to_string(&order)
        .expect("the order file")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines,
        vec!["chao".to_string(), "two".to_string()],
        "the change must stop first and then start manifiestate_two"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The agents change (Juan 2026-12-29), 2 to 1: choosing 1 stops first
/// and then starts `manifiestate_rust` with `ENGINE_GPU=both` and
/// `ENGINE_FOLLOW=0` — the one-engine layout over both cards.
#[gpui_kit::test]
async fn the_agents_change_from_2_to_1_stops_then_starts_rust_with_both(
    cx: &mut TestAppContext,
) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_engine_folder("two-to-one");
    let _home = crate::model_control::HomeOverride::set(&dir);
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    cx.update(|app| {
        view.update(app, |v, cx| {
            // The window shown on 2; choosing 1 mounts the other layout.
            v.agents = 2;
            v.set_agents(1, cx);
        })
    });
    pump_view_until(cx, &view, "the 2-to-1 change", |v| {
        let _ = v;
        std::fs::read_to_string(&order).is_ok_and(|f| f.lines().count() >= 2)
    });
    let lines: Vec<String> = std::fs::read_to_string(&order)
        .expect("the order file")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines,
        vec!["chao".to_string(), "rust GPU=both FOLLOW=0".to_string()],
        "the change must stop first and then start manifiestate_rust with the both-cards variables"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The switch does nothing while a session runs (Juan 2026-12-29), the
/// same rule as the model's stop: no change starts, the number stays and
/// no script runs.
#[gpui_kit::test]
async fn the_agents_switch_does_nothing_while_a_session_runs(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_engine_folder("guard");
    let _home = crate::model_control::HomeOverride::set(&dir);
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    cx.update(|app| {
        view.update(app, |v, cx| {
            if let Some(chat) = v.active_chat_mut() {
                chat.running = true;
            }
            v.set_agents(2, cx);
        })
    });
    let (agents, action, ran) = cx.update(|app| {
        view.update(app, |v, _| {
            (v.agents, v.model_action.is_some(), order.exists())
        })
    });
    assert_eq!(agents, 1, "the switch changed while a session runs");
    assert!(!action, "the switch started a change while a session runs");
    assert!(!ran, "the switch ran a script while a session runs");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The 2026-12-31 task: start_rust_layout does nothing while any session
/// runs or waits for an approval — the model serves those — the same rule
/// as the stop and the switch; no action starts and no script runs.
#[gpui_kit::test]
async fn start_rust_layout_runs_no_script_while_a_session_runs(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_engine_folder("rust-guard");
    let _home = crate::model_control::HomeOverride::set(&dir);
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    cx.update(|app| {
        view.update(app, |v, cx| {
            if let Some(chat) = v.active_chat_mut() {
                chat.running = true;
            }
            v.start_rust_layout(cx);
        })
    });
    let (action, ran) = cx.update(|app| {
        view.update(app, |v, _| (v.model_action.is_some(), order.exists()))
    });
    assert!(
        !action,
        "start_rust_layout started an action while a session runs"
    );
    assert!(
        !ran,
        "start_rust_layout ran a script while a session runs"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The model change (Juan 2027-01-01 task): `mount_model` stops what is
/// mounted, writes the model file — `model_list::choose`, the step between
/// the stop and the start — then starts. The fake rust script reads the
/// model file at its start, so its order line carries the content the file
/// held when the start ran: the order is stop, model file written, start.
#[gpui_kit::test]
async fn mount_model_stops_then_writes_the_model_file_then_starts(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_engine_folder("mount-order");
    let _home = crate::model_control::HomeOverride::set(&dir);
    // The rust script also reads the model file when it starts.
    let model = dir.join(".config/dsh-rs/model");
    std::fs::write(
        dir.join("tools/manifiestate_rust"),
        format!(
            "#!/bin/sh\necho \"rust GPU=${{ENGINE_GPU}} FOLLOW=${{ENGINE_FOLLOW}}\" >> {}\necho \"model=$(cat {} 2>/dev/null)\" >> {}\necho \"Qwen4 ready on :8094 (pid 1)\"\nsleep 30\n",
            order.display(),
            model.display(),
            order.display()
        ),
    )
    .expect("the fake rust script is rewritten");
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    let chosen = dir.join("models/Swift-35B.gguf");
    cx.update(|app| {
        view.update(app, |v, cx| v.mount_model(chosen.clone(), cx));
    });
    pump_view_until(cx, &view, "the model change", |v| {
        let _ = v;
        std::fs::read_to_string(&order).is_ok_and(|f| f.lines().count() >= 3)
    });
    let lines: Vec<String> = std::fs::read_to_string(&order)
        .expect("the order file")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines,
        vec![
            "chao".to_string(),
            "rust GPU=both FOLLOW=0".to_string(),
            format!("model={}", chosen.display()),
        ],
        "the change must stop, write the model file, then start"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The model change (Juan 2027-01-01 task): a start that fails puts the
/// old content back — the model file holds what it held before the change
/// — and the error shows as a failed start does today.
#[gpui_kit::test]
async fn a_failed_model_start_puts_the_old_content_back(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_engine_folder("mount-fail");
    let _home = crate::model_control::HomeOverride::set(&dir);
    // The rust script fails with a line: the start fails.
    std::fs::write(
        dir.join("tools/manifiestate_rust"),
        format!(
            "#!/bin/sh\necho fail >> {}\necho \"port 8094 is already in use\"\nexit 1\n",
            order.display()
        ),
    )
    .expect("the fake rust script is rewritten");
    // The old model file: the content the change must put back.
    std::fs::create_dir_all(dir.join(".config/dsh-rs")).expect("the config folder");
    let model = dir.join(".config/dsh-rs/model");
    std::fs::write(&model, "old-model\n").expect("the old model file");
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.mount_model(dir.join("models/Swift-35B.gguf"), cx)
        });
    });
    pump_view_until(cx, &view, "the failed model change", |v| {
        matches!(v.model_action, Some(ModelAction::Failed { .. }))
    });
    let failure = cx.update(|app| {
        view.update(app, |v, _| match &v.model_action {
            Some(ModelAction::Failed { kind, error, .. }) => Some((*kind, error.clone())),
            _ => None,
        })
    });
    assert_eq!(
        failure,
        Some((FailedKind::Start, "port 8094 is already in use".to_string())),
        "the failed start keeps its error as today"
    );
    assert_eq!(
        std::fs::read_to_string(&model).expect("the model file"),
        "old-model\n",
        "the failed start must put the old content back"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The model change (Juan 2027-01-01 task), the guards of
/// `start_rust_layout`: while a session runs, `mount_model` does nothing —
/// the model file keeps its content and no script runs.
#[gpui_kit::test]
async fn mount_model_writes_nothing_while_a_session_runs(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_engine_folder("mount-guard");
    let _home = crate::model_control::HomeOverride::set(&dir);
    // The old model file: the guard must leave it as it is.
    std::fs::create_dir_all(dir.join(".config/dsh-rs")).expect("the config folder");
    let model = dir.join(".config/dsh-rs/model");
    std::fs::write(&model, "old-model\n").expect("the old model file");
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    cx.update(|app| {
        view.update(app, |v, cx| {
            if let Some(chat) = v.active_chat_mut() {
                chat.running = true;
            }
            v.mount_model(dir.join("models/Swift-35B.gguf"), cx);
        })
    });
    let (action, ran, written) = cx.update(|app| {
        view.update(app, |v, _| {
            (
                v.model_action.is_some(),
                order.exists(),
                std::fs::read_to_string(&model)
                    .map(|text| text != "old-model\n")
                    .unwrap_or(false),
            )
        })
    });
    assert!(
        !action,
        "mount_model started an action while a session runs"
    );
    assert!(
        !ran,
        "mount_model ran a script while a session runs"
    );
    assert!(
        !written,
        "mount_model wrote the model file while a session runs"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The 2026-12-30 task: the join on the wide dock's task line — while a
/// join runs, the line reads "joining" (the amber of "asks you") and the
/// time since the join started at the left, the joined count at the
/// right ("1/2"), and the agents' words never change: a join is not
/// agent work. Between joins and after the turn's end the line reads
/// "tasks joined" with the count, as today. The longest texts —
/// "joining 59m 59s" with "12/12" — stay inside their cell at 1000 px
/// and 1700 px of window width.
///
/// The feed: A writes task 0, B reviews task 1; A then joins task 1 —
/// a task of its own that stays open, so A's writing step and both
/// agents' words never change. The join's start (an epoch millisecond)
/// is set back by `join_age` seconds so the time reads a real join.
fn feed_a_running_join(state: &mut crate::state::ChatState, join_age: u64, join_time: u64) {
    state.apply(crate::state::AppMsg::Event(agent_pair_step(
        join_time,
        "A",
        1,
        "Review the thing",
        "join",
        true,
    )));
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_millis() as u64;
    let join_index = state
        .pair_steps
        .iter()
        .find(|(_, step)| step.word == "join")
        .map(|(index, _)| *index)
        .expect("the join step is open");
    state.agent_step_mut(join_index).unwrap().start = Some(now_ms - join_age * 1000);
}

fn two_todos_one_joined() -> Vec<TodoEntry> {
    vec![
        TodoEntry {
            content: "one".into(),
            status: TodoStatus::Completed,
        },
        TodoEntry {
            content: "two".into(),
            status: TodoStatus::InProgress,
        },
    ]
}

/// During a join, at 1000 px and 1700 px: the line reads "joining" and
/// the time ("42s") at the left and the joined count ("1/2") at the
/// right — nothing is cut, nothing overlaps, everything stays inside
/// its cell; the agents' word probes still draw (the words never
/// change: a join is not agent work).
#[gpui_kit::test]
async fn the_wide_dock_task_line_shows_the_join_while_one_runs(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (_view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    feed_two_running_agent_steps(state);
                    feed_a_running_join(state, 42, 300);
                    state.todos = Some(two_todos_one_joined());
                }
                seed_agent_text_states(&mut view, cx);
                view.scroller.update(cx, |s, cx| s.append(2, cx));
                view
            })
        })
        .await;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let bounds = capture.borrow();
        let get = |name: &str| -> Bounds<Pixels> {
            bounds
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let speed = get("cell-speed");
        let inside = |el: Bounds<Pixels>, name: &str| {
            assert!(
                f32::from(el.origin.x) >= f32::from(speed.origin.x)
                    && f32::from(el.origin.y) >= f32::from(speed.origin.y)
                    && f32::from(el.origin.x) + f32::from(el.size.width)
                        <= f32::from(speed.origin.x) + f32::from(speed.size.width)
                    && f32::from(el.origin.y) + f32::from(el.size.height)
                        <= f32::from(speed.origin.y) + f32::from(speed.size.height),
                "{name} is not inside the SPEED cell at {width}: {el:?} vs {speed:?}"
            );
        };
        let row = get("cell-speed-tasks-row");
        let label = get("cell-speed-tasks-label");
        let joining = get("cell-speed-tasks-joining");
        let join_time = get("cell-speed-tasks-join-time");
        let value = get("cell-speed-tasks-value");
        inside(row, "cell-speed-tasks-row");
        inside(label, "cell-speed-tasks-label");
        inside(joining, "cell-speed-tasks-joining");
        inside(join_time, "cell-speed-tasks-join-time");
        inside(value, "cell-speed-tasks-value");
        // No overlap: the left group before the value.
        assert!(
            f32::from(label.origin.x) + f32::from(label.size.width)
                <= f32::from(value.origin.x) + 0.5,
            "the join label overlaps the value at {width}: {label:?} vs {value:?}"
        );
        assert!(
            f32::from(joining.origin.x) + f32::from(joining.size.width)
                <= f32::from(join_time.origin.x) + 0.5,
            "the joining word overlaps its time at {width}"
        );
        // The texts draw at their sizes: "joining" and "42s" at the left,
        // the count "1/2" at the right.
        assert!(
            f32::from(joining.size.width) >= 40.,
            "the joining word is not drawn at {width}: {joining:?}"
        );
        assert!(
            f32::from(join_time.size.width) >= 15.,
            "the join time is not drawn at {width}: {join_time:?}"
        );
        assert!(
            f32::from(value.size.width) >= 12.,
            "the joined count is not drawn at {width}: {value:?}"
        );
        // The row keeps the 22 px height.
        assert!(
            (f32::from(row.size.height) - 22.).abs() <= 1.,
            "the task row is not 22 px tall at {width}: {row:?}"
        );
        // The agents' words never change: both word probes still draw.
        assert!(bounds.contains_key("cell-speed-now-a-word"), "A's word is gone at {width}");
        assert!(bounds.contains_key("cell-speed-now-b-word"), "B's word is gone at {width}");
    }
}

/// Between joins and after the turn's end: the line reads "tasks joined"
/// with the count, as today — no joining probe, both of them.
#[gpui_kit::test]
async fn the_wide_dock_task_line_between_joins_and_after_the_end(
    cx: &mut TestAppContext,
) {
    let width = 1000.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
                // The steps carry context parts: after the turn's end the
                // dock stays only while the last-context memory is kept,
                // and the memory fills from a step's parts.
                let parts = ContextParts {
                    files: 100,
                    thinking: 50,
                    actions: 50,
                    yours: 0,
                    notes: 0,
                    rules: 0,
                    compact_at: 900,
                    window: 1000,
                };
                for index in [0, 1] {
                    let step = state.agent_step_mut(index).unwrap();
                    step.inner.context_parts = Some(parts);
                    step.inner.context_tokens = Some(200);
                }
                feed_a_running_join(state, 42, 300);
                state.todos = Some(two_todos_one_joined());
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    })
    .await;
    let redraw = |cx: &mut TestAppContext,
                 handle: gpui_kit::AnyWindowHandle,
                 capture: &Probe| {
        capture.borrow_mut().clear();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    };
    // While the join runs the line reads "joining".
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    assert!(capture.borrow().contains_key("cell-speed-tasks-joining"));
    // The join ends: between joins the line keeps "tasks joined".
    cx.update(|app| {
        view.update(app, |view, _| {
            view.active_state_mut().unwrap().apply(
                crate::state::AppMsg::Event(agent_pair_step(
                    400,
                    "A",
                    1,
                    "Review the thing",
                    "join",
                    false,
                )),
            );
        });
    });
    redraw(cx, handle, &capture);
    let bounds = capture.borrow();
    assert!(
        !bounds.contains_key("cell-speed-tasks-joining"),
        "the joining word is drawn between two joins"
    );
    assert!(bounds.contains_key("cell-speed-tasks-label"));
    assert!(bounds.contains_key("cell-speed-tasks-value"));
    // The turn ends: after the end the line keeps "tasks joined" too.
    drop(bounds);
    cx.update(|app| {
        view.update(app, |view, _| {
            view.active_state_mut().unwrap().apply(
                crate::state::AppMsg::Event(agent_pair_env(
                    500,
                    "turn/end",
                    serde_json::json!({ "reason": { "kind": "completed" } }),
                )),
            );
        });
    });
    redraw(cx, handle, &capture);
    let bounds = capture.borrow();
    assert!(
        !bounds.contains_key("cell-speed-tasks-joining"),
        "the joining word is drawn after the turn's end"
    );
    assert!(bounds.contains_key("cell-speed-tasks-label"));
    assert!(bounds.contains_key("cell-speed-tasks-value"));
}

/// The longest texts of the join line at 1000 px and 1700 px:
/// "joining 59m 59s" with "12/12" — the row inside the cell, the value
/// not cut at the cell's edge, nothing overlapping.
#[gpui_kit::test]
async fn the_wide_dock_join_line_longest_texts_stay_inside(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (_view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    feed_two_running_agent_steps(state);
                    feed_a_running_join(state, 59 * 60 + 59, 300);
                    // A task list of twelve, all joined — "12/12".
                    state.todos = Some(
                        (0..12)
                            .map(|_| TodoEntry {
                                content: "one".into(),
                                status: TodoStatus::Completed,
                            })
                            .collect(),
                    );
                }
                seed_agent_text_states(&mut view, cx);
                view.scroller.update(cx, |s, cx| s.append(2, cx));
                view
            })
        })
        .await;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let bounds = capture.borrow();
        let get = |name: &str| -> Bounds<Pixels> {
            bounds
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let speed = get("cell-speed");
        let row = get("cell-speed-tasks-row");
        let label = get("cell-speed-tasks-label");
        let time = get("cell-speed-tasks-join-time");
        let value = get("cell-speed-tasks-value");
        // The row stays inside the cell.
        assert!(
            f32::from(row.origin.x) >= f32::from(speed.origin.x)
                && f32::from(row.origin.x) + f32::from(row.size.width)
                    <= f32::from(speed.origin.x) + f32::from(speed.size.width),
            "the join row is not inside the cell at {width}: {row:?} vs {speed:?}"
        );
        // The value — "12/12" — stays inside the cell and is not cut.
        assert!(
            f32::from(value.origin.x) + f32::from(value.size.width)
                <= f32::from(speed.origin.x) + f32::from(speed.size.width),
            "the join value is cut at {width}: {value:?} vs {speed:?}"
        );
        assert!(
            f32::from(time.size.width) >= 60.,
            "the join time is not \"59m 59s\" at {width}: {time:?}"
        );
        assert!(
            f32::from(value.size.width) >= 50.,
            "the joined count is not \"12/12\" at {width}: {value:?}"
        );
        // No overlap: the left group before the value.
        assert!(
            f32::from(label.origin.x) + f32::from(label.size.width)
                <= f32::from(value.origin.x) + 0.5,
            "the join label overlaps the value at {width}: {label:?} vs {value:?}"
        );
    }
}

/// The build task: the build on the wide dock's task line. The feed
/// mirrors the join's: A writes task 0, B reviews task 1; B then builds
/// the plan's last task (2) — a task of its own that stays open, so both
/// agents' writing steps and words never change. The build's start (an
/// epoch millisecond) is set back by `build_age` seconds so the time
/// reads a real build.
fn feed_a_running_build(state: &mut crate::state::ChatState, build_age: u64, build_time: u64) {
    state.apply(crate::state::AppMsg::Event(agent_pair_step(
        build_time,
        "B",
        2,
        "cargo build --release",
        "build",
        true,
    )));
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_millis() as u64;
    let build_index = state
        .pair_steps
        .iter()
        .find(|(_, step)| step.word == "build")
        .map(|(index, _)| *index)
        .expect("the build step is open");
    state.agent_step_mut(build_index).unwrap().start = Some(now_ms - build_age * 1000);
}

fn three_todos_two_joined() -> Vec<TodoEntry> {
    vec![
        TodoEntry {
            content: "one".into(),
            status: TodoStatus::Completed,
        },
        TodoEntry {
            content: "two".into(),
            status: TodoStatus::Completed,
        },
        TodoEntry {
            content: "three".into(),
            status: TodoStatus::InProgress,
        },
    ]
}

/// During a build, at 1000 px and 1700 px: the line reads "building" and
/// the time ("42s") at the left and the joined count ("2/3") at the
/// right — nothing is cut, nothing overlaps, everything stays inside
/// its cell; the agents' word probes still draw (the words never
/// change: a build is not agent work), and no joining probe draws — no
/// join runs.
#[gpui_kit::test]
async fn the_wide_dock_task_line_shows_the_build_while_one_runs(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (_view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    feed_two_running_agent_steps(state);
                    feed_a_running_build(state, 42, 300);
                    state.todos = Some(three_todos_two_joined());
                }
                seed_agent_text_states(&mut view, cx);
                view.scroller.update(cx, |s, cx| s.append(2, cx));
                view
            })
        })
        .await;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let bounds = capture.borrow();
        let get = |name: &str| -> Bounds<Pixels> {
            bounds
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let speed = get("cell-speed");
        let inside = |el: Bounds<Pixels>, name: &str| {
            assert!(
                f32::from(el.origin.x) >= f32::from(speed.origin.x)
                    && f32::from(el.origin.y) >= f32::from(speed.origin.y)
                    && f32::from(el.origin.x) + f32::from(el.size.width)
                        <= f32::from(speed.origin.x) + f32::from(speed.size.width)
                    && f32::from(el.origin.y) + f32::from(el.size.height)
                        <= f32::from(speed.origin.y) + f32::from(speed.size.height),
                "{name} is not inside the SPEED cell at {width}: {el:?} vs {speed:?}"
            );
        };
        let row = get("cell-speed-tasks-row");
        let label = get("cell-speed-tasks-label");
        let building = get("cell-speed-tasks-building");
        let build_time = get("cell-speed-tasks-build-time");
        let value = get("cell-speed-tasks-value");
        inside(row, "cell-speed-tasks-row");
        inside(label, "cell-speed-tasks-label");
        inside(building, "cell-speed-tasks-building");
        inside(build_time, "cell-speed-tasks-build-time");
        inside(value, "cell-speed-tasks-value");
        // No overlap: the left group before the value.
        assert!(
            f32::from(label.origin.x) + f32::from(label.size.width)
                <= f32::from(value.origin.x) + 0.5,
            "the build label overlaps the value at {width}: {label:?} vs {value:?}"
        );
        assert!(
            f32::from(building.origin.x) + f32::from(building.size.width)
                <= f32::from(build_time.origin.x) + 0.5,
            "the building word overlaps its time at {width}"
        );
        // The texts draw at their sizes: "building" and "42s" at the
        // left, the count "2/3" at the right.
        assert!(
            f32::from(building.size.width) >= 40.,
            "the building word is not drawn at {width}: {building:?}"
        );
        assert!(
            f32::from(build_time.size.width) >= 15.,
            "the build time is not drawn at {width}: {build_time:?}"
        );
        assert!(
            f32::from(value.size.width) >= 12.,
            "the joined count is not drawn at {width}: {value:?}"
        );
        // The row keeps the 22 px height.
        assert!(
            (f32::from(row.size.height) - 22.).abs() <= 1.,
            "the task row is not 22 px tall at {width}: {row:?}"
        );
        // The agents' words never change: both word probes still draw.
        assert!(bounds.contains_key("cell-speed-now-a-word"), "A's word is gone at {width}");
        assert!(bounds.contains_key("cell-speed-now-b-word"), "B's word is gone at {width}");
        // No join runs: the joining probe does not draw.
        assert!(
            !bounds.contains_key("cell-speed-tasks-joining"),
            "the joining word is drawn with only a build at {width}"
        );
    }
}

/// After the build ends — and after the turn's end with a build still
/// running, the end closing every step — the line reads "tasks joined"
/// with the count, as today: no building probe.
#[gpui_kit::test]
async fn the_wide_dock_task_line_after_the_build(
    cx: &mut TestAppContext,
) {
    let width = 1000.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
                // The steps carry context parts: after the turn's end the
                // dock stays only while the last-context memory is kept,
                // and the memory fills from a step's parts.
                let parts = ContextParts {
                    files: 100,
                    thinking: 50,
                    actions: 50,
                    yours: 0,
                    notes: 0,
                    rules: 0,
                    compact_at: 900,
                    window: 1000,
                };
                for index in [0, 1] {
                    let step = state.agent_step_mut(index).unwrap();
                    step.inner.context_parts = Some(parts);
                    step.inner.context_tokens = Some(200);
                }
                feed_a_running_build(state, 42, 300);
                state.todos = Some(three_todos_two_joined());
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    })
    .await;
    let redraw = |cx: &mut TestAppContext,
                 handle: gpui_kit::AnyWindowHandle,
                 capture: &Probe| {
        capture.borrow_mut().clear();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    };
    // While the build runs the line reads "building".
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    assert!(capture.borrow().contains_key("cell-speed-tasks-building"));
    // The build ends: between builds the line keeps "tasks joined".
    cx.update(|app| {
        view.update(app, |view, _| {
            view.active_state_mut().unwrap().apply(
                crate::state::AppMsg::Event(agent_pair_step(
                    400,
                    "B",
                    2,
                    "cargo build --release",
                    "build",
                    false,
                )),
            );
        });
    });
    redraw(cx, handle, &capture);
    let bounds = capture.borrow();
    assert!(
        !bounds.contains_key("cell-speed-tasks-building"),
        "the building word is drawn between two builds"
    );
    assert!(bounds.contains_key("cell-speed-tasks-label"));
    assert!(bounds.contains_key("cell-speed-tasks-value"));
    // The turn ends: after the end the line keeps "tasks joined" too.
    drop(bounds);
    cx.update(|app| {
        view.update(app, |view, _| {
            view.active_state_mut().unwrap().apply(
                crate::state::AppMsg::Event(agent_pair_env(
                    500,
                    "turn/end",
                    serde_json::json!({ "reason": { "kind": "completed" } }),
                )),
            );
        });
    });
    redraw(cx, handle, &capture);
    let bounds = capture.borrow();
    assert!(
        !bounds.contains_key("cell-speed-tasks-building"),
        "the building word is drawn after the turn's end"
    );
    assert!(bounds.contains_key("cell-speed-tasks-label"));
    assert!(bounds.contains_key("cell-speed-tasks-value"));
}

/// With a join and a build running at once, "joining" wins: the joining
/// word and its time draw, the building word does not.
#[gpui_kit::test]
async fn the_wide_dock_task_line_joining_wins_over_a_running_build(
    cx: &mut TestAppContext,
) {
    let width = 1000.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
                feed_a_running_join(state, 42, 300);
                feed_a_running_build(state, 10, 301);
                state.todos = Some(three_todos_two_joined());
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    assert!(
        bounds.contains_key("cell-speed-tasks-joining"),
        "the joining word is gone at {width} while a join runs"
    );
    assert!(
        !bounds.contains_key("cell-speed-tasks-building"),
        "the building word is drawn at {width} while a join runs too"
    );
}

/// The longest texts of the build line at 1000 px and 1700 px:
/// "building 59m 59s" with "12/12" — the row inside the cell, the value
/// not cut at the cell's edge, nothing overlapping, as "joining" does.
#[gpui_kit::test]
async fn the_wide_dock_build_line_longest_texts_stay_inside(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (_view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    feed_two_running_agent_steps(state);
                    feed_a_running_build(state, 59 * 60 + 59, 300);
                    // A task list of twelve, all joined — "12/12".
                    state.todos = Some(
                        (0..12)
                            .map(|_| TodoEntry {
                                content: "one".into(),
                                status: TodoStatus::Completed,
                            })
                            .collect(),
                    );
                }
                seed_agent_text_states(&mut view, cx);
                view.scroller.update(cx, |s, cx| s.append(2, cx));
                view
            })
        })
        .await;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let bounds = capture.borrow();
        let get = |name: &str| -> Bounds<Pixels> {
            bounds
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let speed = get("cell-speed");
        let row = get("cell-speed-tasks-row");
        let label = get("cell-speed-tasks-label");
        let time = get("cell-speed-tasks-build-time");
        let value = get("cell-speed-tasks-value");
        // The row stays inside the cell.
        assert!(
            f32::from(row.origin.x) >= f32::from(speed.origin.x)
                && f32::from(row.origin.x) + f32::from(row.size.width)
                    <= f32::from(speed.origin.x) + f32::from(speed.size.width),
            "the build row is not inside the cell at {width}: {row:?} vs {speed:?}"
        );
        // The value — "12/12" — stays inside the cell and is not cut.
        assert!(
            f32::from(value.origin.x) + f32::from(value.size.width)
                <= f32::from(speed.origin.x) + f32::from(speed.size.width),
            "the build value is cut at {width}: {value:?} vs {speed:?}"
        );
        assert!(
            f32::from(time.size.width) >= 60.,
            "the build time is not \"59m 59s\" at {width}: {time:?}"
        );
        assert!(
            f32::from(value.size.width) >= 50.,
            "the joined count is not \"12/12\" at {width}: {value:?}"
        );
        // No overlap: the left group before the value.
        assert!(
            f32::from(label.origin.x) + f32::from(label.size.width)
                <= f32::from(value.origin.x) + 0.5,
            "the build label overlaps the value at {width}: {label:?} vs {value:?}"
        );
    }
}

/// The 2026-12-30 task: the task list card of a two-agent turn at 1000 px —
/// every row whose piece ran in this turn carries at its right the writing
/// agent's letter and the piece's time ("2m 36s" for A's finished write,
/// "48s" for B's running review), and the long title gives way with an
/// ellipsis: it never covers the letter and the time, and both draw whole
/// inside the card.
#[gpui_kit::test]
async fn the_task_list_letter_and_time_stay_uncovered_at_1000px(
    cx: &mut TestAppContext,
) {
    let width = 1000.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view.sidebar = false;
            {
                let state = view.active_state_mut().unwrap();
                // A two-agent turn: A writes task 0 and ends it, B reviews
                // task 1 and it runs.
                state.apply(crate::state::AppMsg::Event(agent_pair_step(
                    100,
                    "A",
                    0,
                    "Write the thing",
                    "write",
                    true,
                )));
                state.apply(crate::state::AppMsg::Event(agent_pair_step(
                    200,
                    "A",
                    0,
                    "Write the thing",
                    "write",
                    false,
                )));
                state.apply(crate::state::AppMsg::Event(agent_pair_step(
                    300,
                    "B",
                    1,
                    "Review the thing",
                    "review",
                    true,
                )));
                // The piece times from real epoch milliseconds: A's write
                // 156 s ("2m 36s"), finished; B's review running 48 s
                // ("48s").
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("the clock is after the epoch")
                    .as_millis() as u64;
                let write_index = state
                    .pair_steps
                    .iter()
                    .find(|(_, step)| step.word == "write")
                    .map(|(index, _)| *index)
                    .expect("the write step");
                let write = state.agent_step_mut(write_index).unwrap();
                write.start = Some(now_ms - 156_000);
                write.end = Some(now_ms);
                let review_index = state
                    .pair_steps
                    .iter()
                    .find(|(_, step)| step.word == "review")
                    .map(|(index, _)| *index)
                    .expect("the review step");
                state.agent_step_mut(review_index).unwrap().start =
                    Some(now_ms - 48_000);
                state.todos = Some(vec![
                    TodoEntry {
                        content: "a very long title that must give way with an ellipsis to the letter and the time at the row's right"
                            .into(),
                        status: TodoStatus::InProgress,
                    },
                    TodoEntry {
                        content: "Review the thing".into(),
                        status: TodoStatus::Pending,
                    },
                ]);
            }
            // The dock draws the unfolded list only.
            view.active_chat_mut().unwrap().todo_folded = false;
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| {
                panic!(
                    "no bounds captured for `{name}`; captured: {:?}",
                    bounds.keys().collect::<Vec<_>>()
                )
            })
    };
    let card = get("todo-card");
    for row in 0..2 {
        let title = get(&format!("todo-row-{row}-title"));
        let letter = get(&format!("todo-row-{row}-letter"));
        let time = get(&format!("todo-row-{row}-time"));
        // The title gives way: its right edge stops before the letter's
        // left edge — it never covers the letter nor the time.
        assert!(
            f32::from(title.origin.x) + f32::from(title.size.width)
                <= f32::from(letter.origin.x) + 0.5,
            "row {row}: the long title covers the letter at 1000 px: {title:?} vs {letter:?}"
        );
        assert!(
            f32::from(letter.origin.x) + f32::from(letter.size.width)
                <= f32::from(time.origin.x) + 0.5,
            "row {row}: the letter covers the time: {letter:?} vs {time:?}"
        );
        // The letter and the time are never cut: both draw at a positive
        // size and sit fully inside the task list card.
        for (el, name) in [(&letter, "letter"), (&time, "time")] {
            assert!(
                f32::from(el.size.width) > 0. && f32::from(el.size.height) > 0.,
                "row {row}: the {name} collapsed: {el:?}"
            );
            assert!(
                f32::from(el.origin.x) >= f32::from(card.origin.x)
                    && f32::from(el.origin.x) + f32::from(el.size.width)
                        <= f32::from(card.origin.x) + f32::from(card.size.width),
                "row {row}: the {name} is cut by the card: {el:?} vs {card:?}"
            );
        }
    }
}
