//! The Two agents screen (Juan 2026-12-29): the flow — write the goal, see
//! the plan, press Start, follow the run — in the place of the settings
//! panel: the overlay over the chat column, Esc closes it, opening the
//! settings closes it and opening it closes the settings. The title bar's
//! menu opens it ("Two agents" under "Settings"); it has no keyboard
//! shortcut.
//!
//! The phase decides what the card shows — the idle box, planning, failed,
//! ready, the run and the died tail — from the texts of the pair home
//! ([`super::pair_launch::read_phase`]); this file draws it, soft neon on
//! dark like the settings panel. It reads the home on the background
//! executor when it opens and then once a second while it is open; while it
//! is closed nothing is read, and a read that arrives after it closed is
//! dropped. No animation.

use super::*;

/// The four step colours, one per step (Juan 2026-12-29): write cyan,
/// review magenta, fix amber, join green — the theme's neon over dark.
fn step_color(step: pair_run::Step) -> Hsla {
    match step {
        pair_run::Step::Write => theme::nn_cyan(),
        pair_run::Step::Review => theme::nn_magenta(),
        pair_run::Step::Fix => theme::nn_amber(),
        pair_run::Step::Join => theme::nn_model_up(),
    }
}

/// The state of the run, in words.
fn state_word(state: pair_run::RunState) -> &'static str {
    match state {
        pair_run::RunState::Running => "running",
        pair_run::RunState::Finished => "finished",
        pair_run::RunState::Stopped => "stopped",
        pair_run::RunState::Cut => "cut",
    }
}

/// What the Two agents screen shows: the phase of the pair home, when the
/// phase is a run the full screen data (lanes, cards, tasks), and — only
/// when the phase is Ready — the measure of the plan from plan.json. The
/// phase is [`super::pair_launch::read_phase`]'s; the screen is
/// [`pair_run::screen`]'s; the measure is [`pair_run::plan_measure`]'s.
#[derive(Clone)]
pub struct PairData {
    pub phase: pair_run::Phase,
    pub screen: Option<pair_run::Screen>,
    /// The measure of the plan: some only when the phase is Ready and
    /// plan.json exists and parses — none when plan.json is missing or bad,
    /// and then the ready card shows no measure line.
    pub measure: Option<pair_run::PlanMeasure>,
}

/// The pair home: ~/dsh-pair-home. Reads the phase and, when it is a run,
/// the three texts — any may be missing — with "now" and whether the pid of
/// run.json is alive. Runs on the background executor, never on the UI
/// thread. The home is a parameter so tests pass a temp folder and never
/// touch ~/dsh-pair-home.
pub fn read_pair(home: &std::path::Path) -> PairData {
    let phase = pair_launch::read_phase(home);
    let screen = match phase {
        pair_run::Phase::Run => Some(read_run_screen(home)),
        _ => None,
    };
    // The measure of the plan: only when the phase is Ready. A missing or
    // bad plan.json gives none — the ready card then shows no measure
    // line, and the screen never fails.
    let measure = match &phase {
        pair_run::Phase::Ready { .. } => std::fs::read_to_string(home.join("plan.json"))
            .ok()
            .filter(|text| serde_json::from_str::<serde_json::Value>(text).is_ok())
            .map(|text| pair_run::plan_measure(&text)),
        _ => None,
    };
    PairData { phase, screen, measure }
}

/// The run screen: reads run.json, events.jsonl and result.json — any may
/// be missing — with "now" and whether the pid of run.json is alive, and
/// hands them to [`pair_run::screen`].
fn read_run_screen(home: &std::path::Path) -> pair_run::Screen {
    let read = |name: &str| std::fs::read_to_string(home.join(name)).ok();
    pair_run::screen(
        read("run.json").as_deref(),
        read("events.jsonl").as_deref(),
        read("result.json").as_deref(),
        now_ms(),
        pid_alive,
    )
}

/// "Now" in unix milliseconds, for the minutes since a start.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Whether a pid is alive: on Linux /proc carries a folder per process.
fn pid_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

/// The panel: the overlay over the chat column — the same place as the
/// settings panel, the same wash, and a click outside the card closes it,
/// the way the ✕ does.
pub fn panel(
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    window_width: f32,
) -> gpui::AnyElement {
    div()
        .id("pair-overlay")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .flex_col()
        .justify_center()
        .items_center()
        .p(px(8.))
        .overflow_y_scroll()
        .bg(Hsla::from(rgb(0x02060A)).alpha(0.6))
        .occlude()
        .on_click({
            let weak = weak.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |view, cx| {
                        view.pair_open = false;
                        // Clicking elsewhere cancels the Stop ask.
                        view.pair_stop_ask = false;
                        cx.notify();
                    });
                }
            }
        })
        .child(card(view, weak, probe, window_width))
        .test_support()
        .into_any_element()
}

/// The card: radius 16, opaque `#02060A`, a 1 px `#124752` border, a cyan
/// glow shadow — the settings card's own. Under 700 px of window width the
/// two agent cards go one above the other.
fn card(
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    window_width: f32,
) -> gpui::AnyElement {
    let fill = Hsla::from(rgb(0x02060A));
    let glow = theme::nn_start_card_focus_glow();
    let stacked = window_width < 700.;
    let mut card = div()
        .id("pair-panel")
        .flex()
        .flex_col()
        .max_w(px(860.))
        .w_full()
        .flex_shrink_0()
        // Capped to the chat column's height: the task list scrolls inside
        // the card instead of the card overflowing the column.
        .max_h_full()
        .rounded(px(16.))
        .bg(fill)
        .border_1()
        .border_color(theme::nn_start_card_border())
        .shadow(vec![BoxShadow::new(px(0.), px(0.), glow).blur_radius(px(14.))])
        .p(px(8.))
        // A click inside the card stops here: it must not reach the
        // overlay's close handler.
        .on_click(|_: &ClickEvent, _: &mut Window, cx: &mut App| {
            cx.stop_propagation();
        })
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-panel".into(), bounds);
            }
        })
        .child(header(view, weak, probe).test_support());
    match &view.pair_data {
        // The first read has not answered yet: "…", like the settings.
        None => card = card.child(
            div()
                .text_size(theme::TEXT_SMALL)
                .text_color(theme::nn_dim_ink())
                .pt(px(8.))
                .child("…"),
        ),
        Some(data) => match &data.phase {
            // (1) Run data exists: today's screen — the lanes, the agent
            // cards, the task list, the header — exactly as they are.
            pair_run::Phase::Run => match &data.screen {
                None => card = card.child(
                    div()
                        .text_size(theme::TEXT_SMALL)
                        .text_color(theme::nn_dim_ink())
                        .pt(px(8.))
                        .child("…"),
                ),
                Some(screen) => {
                    // The goal box of New goal, over the finished run and
                    // above it: it deletes nothing, and it goes away when
                    // a new plan starts.
                    if view.pair_goal_box_open {
                        card = card.child(idle_box(view, weak, probe));
                    }
                    // With no events.jsonl there is no run to show: one line.
                    if !screen.has_events {
                        card = card.child(
                            div()
                                .text_size(theme::TEXT_SMALL)
                                .text_color(theme::nn_dim_ink())
                                .pt(px(8.))
                                .child("No run yet. Start one with dsh-pair run."),
                        );
                    } else {
                        card = card
                            .child(lanes(screen, probe))
                            .child(legend(probe))
                            .child(agent_cards(screen, probe, stacked))
                            .child(task_list(screen, probe));
                    }
                }
            },
            // The special case: the last lines of run.log instead of the
            // lanes — with the goal box over it, when New goal was pressed.
            pair_run::Phase::Died { log } => {
                if view.pair_goal_box_open {
                    card = card.child(idle_box(view, weak, probe));
                }
                card = card.child(died_body(log));
            }
            // (2) planning.json says "planning".
            pair_run::Phase::Planning { started_at_ms } => {
                card = card.child(planning_body(*started_at_ms, probe));
            }
            // (3) planning.json says "failed": the error, the goal still in
            // the box.
            pair_run::Phase::Failed { error, .. } => {
                card = card.child(failed_body(error, view, weak, probe));
            }
            // (4) planning.json says "ready": the measure line over the
            // tasks, the tasks, Start and Discard.
            pair_run::Phase::Ready { rows } => {
                card = card.child(ready_body(
                    rows,
                    data.measure.as_ref(),
                    probe,
                    view,
                    weak,
                ));
            }
            // (5) Nothing of the above: the idle box.
            pair_run::Phase::Idle => card = card.child(idle_box(view, weak, probe)),
        },
    }
    // A spawn failure (no binary): one error line in the card; the goal
    // stays in the box.
    if let Some(error) = &view.pair_spawn_error {
        card = card.child(error_line(error));
    }
    // The planner ended before it wrote planning.json: one amber line
    // under the card, like the spawn error.
    if view.pair_planner_ended {
        card = card.child(planner_ended_line());
    }
    card.into_any_element()
}

/// The head of the card: "Two agents", the state of the phase — for a run,
/// its state, minutes and goal on at most 2 lines — the Stop button while
/// the run runs, the New goal button of a finished or died run, and the ✕.
fn header(
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Stateful<Div> {
    let (status, minutes, goal, show_stop, show_new_goal) = match &view.pair_data {
        None => ("…".to_string(), None, None, false, false),
        Some(data) => match &data.phase {
            pair_run::Phase::Run => match &data.screen {
                Some(screen) => (
                    state_word(screen.state).to_string(),
                    Some(screen.minutes),
                    screen.goal.clone(),
                    screen.state == pair_run::RunState::Running,
                    matches!(
                        screen.state,
                        pair_run::RunState::Finished | pair_run::RunState::Stopped
                    ),
                ),
                None => ("…".to_string(), None, None, false, false),
            },
            pair_run::Phase::Died { .. } => ("died".to_string(), None, None, false, true),
            pair_run::Phase::Planning { .. } => ("planning".to_string(), None, None, false, false),
            pair_run::Phase::Failed { .. } => ("failed".to_string(), None, None, false, false),
            pair_run::Phase::Ready { .. } => ("ready".to_string(), None, None, false, false),
            pair_run::Phase::Idle => ("idle".to_string(), None, None, false, false),
        },
    };
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::nn_ink())
                .whitespace_nowrap()
                .child("Two agents"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme::TEXT_LABEL)
                .text_color(theme::nn_cyan())
                .whitespace_nowrap()
                .text_ellipsis()
                .child(match minutes {
                    Some(minutes) => format!("{status} · {minutes:.1} min"),
                    None => status.clone(),
                }),
        );
    if show_stop {
        row = row.child(stop_button(view.pair_stop_ask, weak, probe));
    }
    if show_new_goal {
        // A finished or died run shows the button: it opens the goal box
        // over the run and deletes nothing.
        row = row.child(pair_button(
            "pair-new-goal",
            "New goal",
            weak,
            probe,
            true,
            |view, cx| view.pair_new_goal(cx),
        ));
    }
    row = row.child(close_button(weak));
    let mut head = div()
        .id("pair-header")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .pb(px(2.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-header".into(), bounds);
            }
        })
        .child(row);
    if let Some(goal) = goal {
        head = head.child(
            div()
                .text_size(theme::TEXT_SMALL)
                .text_color(theme::nn_dim_ink())
                .line_clamp(2)
                .text_ellipsis()
                .child(goal),
        );
    }
    head
}

/// The ✕: the same button as the settings panel's, closing this panel.
fn close_button(weak: &WeakEntity<ChatView>) -> Stateful<Div> {
    div()
        .id("pair-close")
        .cursor_pointer()
        .rounded(px(8.))
        .px(px(10.))
        .py(px(6.))
        .text_size(px(16.))
        .text_color(theme::nn_dim_ink())
        .on_click({
            let weak = weak.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |view, cx| {
                        view.pair_open = false;
                        // Closing the panel cancels the Stop ask.
                        view.pair_stop_ask = false;
                        cx.notify();
                    });
                }
            }
        })
        .child("✕")
}

/// The Stop button of a running run: the first click asks — the button
/// becomes a confirmation — and the confirming click stops. The ask lives
/// in [`ChatView::pair_stop_ask`]; [`ChatView::pair_stop`] carries the
/// two clicks and the comm check of the kill.
fn stop_button(
    asking: bool,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Stateful<Div> {
    let (label, color) = if asking {
        ("Stop — really?", theme::nn_amber())
    } else {
        ("Stop", theme::nn_dim_ink())
    };
    div()
        .id("pair-stop")
        .cursor_pointer()
        .rounded(px(8.))
        .border_1()
        .border_color(if asking { color } else { theme::nn_start_card_border() })
        .bg(Hsla::from(rgb(0x02060A)))
        .px(px(10.))
        .py(px(4.))
        .text_size(theme::TEXT_LABEL)
        .text_color(color)
        .whitespace_nowrap()
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-stop".into(), bounds);
            }
        })
        .on_click({
            let weak = weak.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |view, cx| view.pair_stop(cx));
                }
            }
        })
        .child(label)
}

/// A button of the pair card: the settings card's own — radius 8, `#02060A`
/// fill, `#124752` border, cyan ink — with an id for the layout tests and
/// the view's method as its click. `enabled` false draws it dim and without
/// a click — a Plan or Start off while a click is pending or the goal is
/// empty.
fn pair_button(
    id: &'static str,
    label: &'static str,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    enabled: bool,
    action: impl Fn(&mut ChatView, &mut Context<ChatView>) + 'static,
) -> Stateful<Div> {
    let mut button = div()
        .id(id)
        .rounded(px(8.))
        .border_1()
        .border_color(theme::nn_start_card_border())
        .bg(Hsla::from(rgb(0x02060A)))
        .px(px(12.))
        .py(px(6.))
        .text_size(px(14.))
        .whitespace_nowrap()
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert(id.to_string(), bounds);
            }
        });
    if enabled {
        button = button
            .cursor_pointer()
            .text_color(theme::nn_ink())
            .on_click({
                let weak = weak.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |view, cx| action(view, cx));
                    }
                }
            });
    } else {
        button = button.text_color(theme::nn_dim_ink());
    }
    button.child(label)
}

/// The idle box: an editable text box for the goal, the folder of the repo
/// with the folders-only picker, and the Plan button — off while the goal
/// is empty or a click is pending.
fn idle_box(
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Stateful<Div> {
    let plan_enabled = !view.pair_goal_empty && !view.pair_action_pending;
    div()
        .id("pair-idle")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(6.))
        .pt(px(6.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-idle".into(), bounds);
            }
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(theme::TEXT_LABEL)
                        .text_color(theme::nn_dim_ink())
                        .child("Goal"),
                )
                .child(
                    div()
                        .id("pair-goal")
                        .w_full()
                        .on_prepaint({
                            let probe = probe.clone();
                            move |bounds, _, _| {
                                probe.borrow_mut().insert("pair-goal".into(), bounds);
                            }
                        })
                        .child(Input::new(&view.pair_goal_input).appearance(false)),
                ),
        )
        .child(
            div()
                .id("pair-folder")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("pair-folder".into(), bounds);
                    }
                })
                .child(
                    div()
                        .text_size(theme::TEXT_LABEL)
                        .text_color(theme::nn_dim_ink())
                        .whitespace_nowrap()
                        .child("Repo"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme::TEXT_SMALL)
                        .text_color(theme::nn_ink())
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(view.pair_folder.clone()),
                )
                .child(pair_button(
                    "pair-folder-pick",
                    "Choose…",
                    weak,
                    probe,
                    true,
                    |view, cx| view.pair_pick_folder(cx),
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .child(pair_button(
                    "pair-plan",
                    "Plan",
                    weak,
                    probe,
                    plan_enabled,
                    |view, cx| view.pair_plan(cx),
                )),
        )
}

/// The planning card: the word "planning" and the minutes since its
/// started_at_ms.
fn planning_body(
    started_at_ms: u64,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Stateful<Div> {
    let minutes = now_ms().saturating_sub(started_at_ms) as f64 / 60_000.0;
    div()
        .id("pair-planning")
        .text_size(theme::TEXT_LABEL)
        .text_color(theme::nn_cyan())
        .pt(px(8.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-planning".into(), bounds);
            }
        })
        .child(format!("planning · {minutes:.1} min"))
}

/// The failed card: the error text, with the goal still in the goal box —
/// the idle box under the error, so the user can fix and press Plan again.
fn failed_body(
    error: &str,
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> gpui::AnyElement {
    div()
        .id("pair-failed")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(4.))
        .pt(px(6.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-failed".into(), bounds);
            }
        })
        .child(
            div()
                .id("pair-error")
                .text_size(theme::TEXT_SMALL)
                .text_color(theme::nn_amber())
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("pair-error".into(), bounds);
                    }
                })
                .child(error.to_string()),
        )
        .child(idle_box(view, weak, probe))
        .into_any_element()
}

/// The ready card: the tasks of plan.json in order — each with its number,
/// title, files, what it needs and which one it proves — in a list that
/// scrolls, with the buttons Start and Discard. Over the list, one line
/// with the measure of the plan — total minutes, longest chain and best
/// speedup — when plan.json exists and parses. Start is off while a click
/// is pending. Under the plan list, the run.log tail of a Start whose
/// child ended without writing run.json.
fn ready_body(
    rows: &[pair_run::PlanRow],
    measure: Option<&pair_run::PlanMeasure>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
) -> Stateful<Div> {
    let mut list = div()
        .id("pair-plan-tasks")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(40.))
        .overflow_y_scroll()
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-plan-tasks".into(), bounds);
            }
        });
    for row in rows {
        list = list.child(plan_task_row(row));
    }
    let mut ready = div()
        .id("pair-ready")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .pt(px(6.))
        .gap(px(6.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-ready".into(), bounds);
            }
        });
    // The measure of the plan, over the tasks. A missing or bad plan.json
    // gives none: no line, and the screen never fails.
    if let Some(measure) = measure {
        ready = ready.child(measure_line(measure, probe));
    }
    ready = ready.child(list);
    // The run.log tail of a Start whose child ended without writing
    // run.json, under the plan list.
    if let Some(tail) = &view.pair_run_log_tail {
        ready = ready.child(run_log_tail(tail));
    }
    ready.child(
        div()
            .id("pair-actions")
            .flex()
            .flex_row()
            .flex_shrink_0()
            .gap(px(8.))
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("pair-actions".into(), bounds);
                }
            })
            .child(pair_button(
                "pair-start",
                "Start",
                weak,
                probe,
                !view.pair_action_pending,
                |view, cx| view.pair_start(cx),
            ))
            .child(pair_button(
                "pair-discard",
                "Discard",
                weak,
                probe,
                true,
                |view, cx| view.pair_discard(cx),
            )),
    )
}

/// The measure line of the ready card, over the tasks: one line, in a
/// fixed order — the total minutes, the longest chain and the best
/// speedup.
fn measure_line(
    measure: &pair_run::PlanMeasure,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Stateful<Div> {
    div()
        .id("pair-measure")
        .flex_shrink_0()
        .text_size(theme::TEXT_SMALL)
        .text_color(theme::nn_dim_ink())
        .whitespace_nowrap()
        .text_ellipsis()
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-measure".into(), bounds);
            }
        })
        .child(format!(
            "total {:.1} min · longest chain {:.1} min · best {:.1}×",
            measure.total, measure.longest, measure.best
        ))
}

/// One task of the plan in the ready list: the 1-based number, the title,
/// the files, what it needs and which one it proves.
fn plan_task_row(row: &pair_run::PlanRow) -> Div {
    let needs = if row.needs.is_empty() {
        "—".to_string()
    } else {
        format!(
            "needs {}",
            row.needs
                .iter()
                .map(|need| need + 1)
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let proves = match row.proves {
        Some(prove) => format!("proves {}", prove + 1),
        None => "—".to_string(),
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .py(px(3.))
        .child(
            div()
                .w(px(22.))
                .text_right()
                .text_size(theme::TEXT_SMALL)
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .child((row.id + 1).to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme::TEXT_SMALL)
                .text_color(theme::nn_ink())
                .whitespace_nowrap()
                .text_ellipsis()
                .child(row.title.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme::TEXT_SMALL)
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .text_ellipsis()
                .child(row.files.join(", ")),
        )
        .child(
            div()
                .text_size(theme::TEXT_LABEL)
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .child(needs),
        )
        .child(
            div()
                .text_size(theme::TEXT_LABEL)
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .child(proves),
        )
}

/// The died card: the last lines of run.log in the home instead of the
/// lanes — the run.json exists, its result.json is missing and its pid is
/// gone. A missing run.log is none: one dim line.
fn died_body(log: &[String]) -> Stateful<Div> {
    let mut body = div()
        .id("pair-died")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(20.))
        .overflow_y_scroll()
        .pt(px(6.));
    if log.is_empty() {
        body = body.child(
            div()
                .text_size(theme::TEXT_SMALL)
                .text_color(theme::nn_dim_ink())
                .child("no run.log"),
        );
    } else {
        for line in log {
            body = body.child(
                div()
                    .text_size(theme::TEXT_SMALL)
                    .text_color(theme::nn_dim_ink())
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(line.clone()),
            );
        }
    }
    body
}

/// One error line of a failed spawn (no binary), in the card; the goal
/// stays in the box.
fn error_line(error: &str) -> Stateful<Div> {
    div()
        .id("pair-spawn-error")
        .text_size(theme::TEXT_SMALL)
        .text_color(theme::nn_amber())
        .pt(px(4.))
        .child(error.to_string())
}

/// One amber line: the planner ended before it wrote planning.json — under
/// the card like the spawn error.
fn planner_ended_line() -> Stateful<Div> {
    div()
        .id("pair-planner-ended")
        .text_size(theme::TEXT_SMALL)
        .text_color(theme::nn_amber())
        .pt(px(4.))
        .child("the planner ended")
}

/// The run.log tail of a Start whose child ended without writing run.json:
/// the last lines under the plan list of the ready card. An empty log is
/// one dim line, "no run.log", like the died card.
fn run_log_tail(log: &[String]) -> Stateful<Div> {
    let mut body = div()
        .id("pair-run-log-tail")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .max_h(px(120.))
        .overflow_y_scroll()
        .pt(px(2.));
    if log.is_empty() {
        body = body.child(
            div()
                .text_size(theme::TEXT_SMALL)
                .text_color(theme::nn_dim_ink())
                .child("no run.log"),
        );
    } else {
        for line in log {
            body = body.child(
                div()
                    .text_size(theme::TEXT_SMALL)
                    .text_color(theme::nn_dim_ink())
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(line.clone()),
            );
        }
    }
    body
}

/// The three lanes on one time scale: A, B and the joins of both, under
/// them. The names share one width, so the three lanes start at the same x.
fn lanes(screen: &pair_run::Screen, probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>) -> Stateful<Div> {
    div()
        .id("pair-lanes")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(1.))
        .pb(px(2.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-lanes".into(), bounds);
            }
        })
        .child(lane_row(
            "A",
            &screen.lanes[0].blocks,
            &format!(
                "working {:.1} min, waiting {:.1} min",
                screen.lanes[0].working, screen.lanes[0].waiting
            ),
            screen.minutes,
            probe,
            "pair-lane-a",
        ))
        .child(lane_row(
            "B",
            &screen.lanes[1].blocks,
            &format!(
                "working {:.1} min, waiting {:.1} min",
                screen.lanes[1].working, screen.lanes[1].waiting
            ),
            screen.minutes,
            probe,
            "pair-lane-b",
        ))
        .child(lane_row(
            "Joins",
            &screen.joins.blocks,
            &format!("{} joins, {:.1} min", screen.joins.count, screen.joins.minutes),
            screen.minutes,
            probe,
            "pair-lane-joins",
        ))
}

/// The width of the three lane names: wide enough for "Joins" at the label
/// size, so the three lanes start at the same x.
const LANE_NAME_W: Pixels = px(38.);

/// One lane: the name at the left, the blocks at their place in time, and
/// its minutes at the right.
fn lane_row(
    name: &str,
    blocks: &[pair_run::Block],
    right: &str,
    end: f64,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    key: &'static str,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .w(LANE_NAME_W)
                .text_size(theme::TEXT_LABEL)
                .font_weight(FontWeight::BOLD)
                .text_color(theme::nn_ink())
                .child(name.to_string()),
        )
        .child(lane_area(blocks, end, probe, key))
        .child(
            div()
                .w(px(200.))
                .text_right()
                .text_size(theme::TEXT_LABEL)
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .text_ellipsis()
                .child(right.to_string()),
        )
}

/// The place of a block in the lane, as fractions of the lane: left and
/// width. A block shorter than the lane's minimum shows at 2 px wide.
fn block_fraction(block: &pair_run::Block, end: f64) -> (f32, f32) {
    (
        (block.from / end) as f32,
        ((block.to - block.from) / end).max(0.0) as f32,
    )
}

/// The lane's blocks, each in an absolute position inside the lane: left =
/// from / end and width = (to - from) / end, as fractions of the lane, with
/// a minimum width of 2 px. Overlapping blocks sit where they are; a run
/// shorter than 1 minute still fills its place. With end 0 no block is
/// drawn. The waiting time is the dark lane showing through.
fn lane_area(
    blocks: &[pair_run::Block],
    end: f64,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    key: &'static str,
) -> Stateful<Div> {
    let mut area = div()
        .id(key)
        .relative()
        .flex()
        .flex_row()
        .flex_1()
        .h(px(18.))
        .rounded(px(5.))
        .overflow_hidden()
        .bg(Hsla::from(rgb(0x03090D)))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert(key.into(), bounds);
            }
        });
    if end > 0.0 {
        for block in blocks {
            let (left, width) = block_fraction(block, end);
            area = area.child(
                div()
                    .absolute()
                    .top_0()
                    .left(Length::Definite(DefiniteLength::Fraction(left)))
                    .h(px(18.))
                    .w(DefiniteLength::Fraction(width))
                    .min_w(px(2.))
                    .rounded(px(3.))
                    .bg(step_color(block.step)),
            );
        }
    }
    area
}

/// The legend: the four steps, one swatch each.
fn legend(
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Stateful<Div> {
    let mut legend = div()
        .id("pair-legend")
        .flex()
        .flex_row()
        .flex_shrink_0()
        .gap(px(12.))
        .pb(px(2.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-legend".into(), bounds);
            }
        });
    for step in pair_run::Step::ALL {
        legend = legend.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .child(
                    div()
                        .w(px(10.))
                        .h(px(10.))
                        .rounded(px(2.))
                        .bg(step_color(step)),
                )
                .child(
                    div()
                        .text_size(theme::TEXT_LABEL)
                        .text_color(theme::nn_dim_ink())
                        .child(step.word()),
                ),
        );
    }
    legend
}

/// The two agent cards, side by side — or one above the other under 700 px.
fn agent_cards(
    screen: &pair_run::Screen,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    stacked: bool,
) -> Stateful<Div> {
    let cards = [
        agent_card(screen, 'A', &screen.lanes[0], probe, "pair-card-a"),
        agent_card(screen, 'B', &screen.lanes[1], probe, "pair-card-b"),
    ];
    let mut row = div().id("pair-cards").flex().flex_shrink_0().pb(px(2.));
    if stacked {
        row = row.flex_col().gap(px(6.));
    } else {
        row = row.flex_row().gap(px(8.));
    }
    for card in cards {
        row = row.child(card);
    }
    row
}

/// One agent's card: its name, then the step and the task it does now and
/// for how long, or "waiting" and for how long. When the run is finished,
/// the card says "done"; when it was cut, "cut"; when it was stopped,
/// "stopped".
fn agent_card(
    screen: &pair_run::Screen,
    agent: char,
    lane: &pair_run::Lane,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    key: &'static str,
) -> Stateful<Div> {
    div()
        .id(key)
        .flex_1()
        .min_w_0()
        .rounded(px(10.))
        .border_1()
        .border_color(theme::nn_line())
        .bg(theme::nn_card_solid())
        .p(px(6.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert(key.into(), bounds);
            }
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(theme::TEXT_LABEL)
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::nn_cyan())
                        .child(agent.to_string()),
                )
                .child(card_body(screen, lane)),
        )
}

/// What the agent card says: "done" when the run is finished, "cut" when it
/// was cut, "stopped" when it was stopped; while it runs, the open step and
/// its task for how long, or "waiting" for how long.
fn card_text(screen: &pair_run::Screen, lane: &pair_run::Lane) -> String {
    match screen.state {
        pair_run::RunState::Finished => "done".to_string(),
        pair_run::RunState::Stopped => "stopped".to_string(),
        pair_run::RunState::Cut => "cut".to_string(),
        pair_run::RunState::Running => match lane.blocks.iter().find(|block| block.open) {
            Some(block) => format!(
                "{} {} — {:.1} min",
                block.step.word(),
                block.title,
                screen.minutes - block.from
            ),
            None => {
                // Waiting: since the last block ended, or since the start
                // when the agent has no block at all.
                let since = lane
                    .blocks
                    .iter()
                    .map(|block| block.to)
                    .fold(0.0f64, f64::max);
                format!("waiting — {:.1} min", screen.minutes - since)
            }
        },
    }
}

fn card_body(screen: &pair_run::Screen, lane: &pair_run::Lane) -> Div {
    let text = card_text(screen, lane);
    div()
        .text_size(theme::TEXT_SMALL)
        .text_color(theme::nn_ink())
        .whitespace_nowrap()
        .text_ellipsis()
        .child(text)
}

/// The list of tasks: number, title, state and the agent that wrote it. It
/// scrolls.
fn task_list(screen: &pair_run::Screen, probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>) -> Stateful<Div> {
    let mut list = div()
        .id("pair-tasks")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(20.))
        .overflow_y_scroll()
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-tasks".into(), bounds);
            }
        });
    for task in &screen.tasks {
        list = list.child(task_row(task));
    }
    list
}

/// One task row: the number, the title (cut with an ellipsis), the state
/// and the agent that wrote it.
fn task_row(task: &pair_run::TaskRow) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .py(px(3.))
        .child(
            div()
                .w(px(22.))
                .text_right()
                .text_size(theme::TEXT_LABEL)
                .text_color(theme::nn_dim_ink())
                .child(task.number.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme::TEXT_SMALL)
                .text_color(theme::nn_ink())
                .whitespace_nowrap()
                .text_ellipsis()
                .child(task.title.clone()),
        )
        .child(
            div()
                .w(px(100.))
                .text_right()
                .text_size(theme::TEXT_LABEL)
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .text_ellipsis()
                .child(state_text(&task.state)),
        )
        .child(
            div()
                .w(px(14.))
                .text_right()
                .text_size(theme::TEXT_LABEL)
                .text_color(theme::nn_dim_ink())
                .child(task.agent.map(|agent| agent.to_string()).unwrap_or_else(|| "—".into())),
        )
}

/// The state of a task, in words.
fn state_text(state: &pair_run::TaskState) -> String {
    match state {
        pair_run::TaskState::Joined => "joined".to_string(),
        pair_run::TaskState::Open { step, .. } => format!("{} (now)", step.word()),
        pair_run::TaskState::Ended(step) => step.word().to_string(),
        pair_run::TaskState::NotStarted => "not started".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{block_fraction, card_text};
    use crate::pair_run;

    fn block(from: f64, to: f64) -> pair_run::Block {
        pair_run::Block {
            step: pair_run::Step::Write,
            id: 0,
            title: "one".into(),
            from,
            to,
            open: false,
        }
    }

    /// The blocks sit at their place in time: a lane with blocks 0 to 4 and
    /// 2 to 3, then 6 to 8, with end 8 — the last one starts at 75 % of the
    /// lane and ends at its right edge, within 2 px.
    #[test]
    fn the_last_block_starts_at_75_percent_and_ends_at_the_right_edge() {
        let lane_w = 800.0f32;
        let end = 8.0f64;
        let blocks = [block(0.0, 4.0), block(2.0, 3.0), block(6.0, 8.0)];
        for (i, b) in blocks.iter().enumerate() {
            let (left, width) = block_fraction(b, end);
            let left_px = left * lane_w;
            let width_px = (width * lane_w).max(2.0);
            let want_left = (b.from / end) as f32 * lane_w;
            assert!(
                (left_px - want_left).abs() <= 2.0,
                "block {i} ({}..{}) does not start at its place: {left_px} vs {want_left}",
                b.from,
                b.to
            );
            if i == 2 {
                assert!(
                    (left_px - 0.75 * lane_w).abs() <= 2.0,
                    "the last block does not start at 75 %: {left_px}"
                );
                assert!(
                    (left_px + width_px - lane_w).abs() <= 2.0,
                    "the last block does not end at the right edge: {}",
                    left_px + width_px
                );
            }
        }
    }

    /// The card says the word of each state that is not running: "done"
    /// when finished, "stopped" when stopped, "cut" when cut.
    #[test]
    fn the_card_says_the_word_of_each_state_that_is_not_running() {
        let lane = pair_run::Lane {
            name: 'A',
            blocks: vec![],
            working: 0.0,
            waiting: 0.0,
        };
        for (state, word) in [
            (pair_run::RunState::Finished, "done"),
            (pair_run::RunState::Stopped, "stopped"),
            (pair_run::RunState::Cut, "cut"),
        ] {
            let screen = pair_run::Screen {
                has_events: true,
                state,
                minutes: 0.0,
                stopped: None,
                goal: None,
                lanes: [lane.clone(), lane.clone()],
                joins: pair_run::JoinLane {
                    blocks: vec![],
                    count: 0,
                    minutes: 0.0,
                },
                tasks: vec![],
            };
            assert_eq!(card_text(&screen, &lane), word, "state {state:?}");
        }
    }
}