//! The Two agents screen (Juan 2026-12-29): a read-only view over a
//! dsh-pair run, live or finished, in the place of the settings panel — the
//! overlay over the chat column, Esc closes it, opening the settings closes
//! it and opening it closes the settings. The title bar's menu opens it
//! ("Two agents" under "Settings"); it has no keyboard shortcut.
//!
//! It reads ~/dsh-pair-home on the background executor when it opens and
//! then once a second while it is open; while it is closed nothing is read,
//! and a read that arrives after it closed is dropped. The data itself is
//! [`super::pair_run`]'s — this file draws it, soft neon on dark like the
//! settings panel. No animation.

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

/// The pair home: ~/dsh-pair-home. Reads the three texts — any may be
/// missing — with "now" and whether the pid of run.json is alive, and hands
/// them to [`pair_run::screen`]. Runs on the background executor, never on
/// the UI thread.
pub fn read_screen() -> pair_run::Screen {
    let home = std::env::var_os("HOME").map(|home| {
        std::path::Path::new(&home).join("dsh-pair-home")
    });
    let read = |name: &str| {
        home.as_ref()
            .and_then(|home| std::fs::read_to_string(home.join(name)).ok())
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    pair_run::screen(
        read("run.json").as_deref(),
        read("events.jsonl").as_deref(),
        read("result.json").as_deref(),
        now_ms,
        pid_alive,
    )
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
        .p(px(12.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-panel".into(), bounds);
            }
        })
        .child(header(view, weak, probe));
    match &view.pair_data {
        // The first read has not answered yet: "…", like the settings.
        None => card = card.child(
            div()
                .text_size(theme::TEXT_SMALL)
                .text_color(theme::nn_dim_ink())
                .pt(px(8.))
                .child("…"),
        ),
        Some(screen) => {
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
    }
    card.into_any_element()
}

/// The head of the card: "Two agents", the state of the run, its minutes
/// and the goal of the plan on at most 2 lines, and the ✕.
fn header(
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Stateful<Div> {
    let (state, minutes) = match &view.pair_data {
        Some(screen) => (state_word(screen.state), Some(screen.minutes)),
        None => ("…", None),
    };
    let goal = view.pair_data.as_ref().and_then(|screen| screen.goal.clone());
    let mut head = div()
        .id("pair-header")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .pb(px(4.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-header".into(), bounds);
            }
        })
        .child(
            div()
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
                            Some(minutes) => format!("{state} · {minutes:.1} min"),
                            None => state.to_string(),
                        }),
                )
                .child(close_button(weak)),
        );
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
                        cx.notify();
                    });
                }
            }
        })
        .child("✕")
}

/// The two lanes on one time scale, A and B.
fn lanes(screen: &pair_run::Screen, probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>) -> Stateful<Div> {
    div()
        .id("pair-lanes")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(2.))
        .pb(px(4.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("pair-lanes".into(), bounds);
            }
        })
        .child(lane_row(&screen.lanes[0], screen.minutes, probe, "pair-lane-a"))
        .child(lane_row(&screen.lanes[1], screen.minutes, probe, "pair-lane-b"))
}

/// One lane: the name at the left, the blocks at their place in time, and
/// "working X min, waiting Y min" at the right. A block narrower than 2 px
/// is drawn 2 px wide; the waiting time is the dark lane showing through.
fn lane_row(
    lane: &pair_run::Lane,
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
                .w(px(14.))
                .text_size(theme::TEXT_LABEL)
                .font_weight(FontWeight::BOLD)
                .text_color(theme::nn_ink())
                .child(lane.name.to_string()),
        )
        .child(lane_area(lane, end, probe, key))
        .child(
            div()
                .w(px(200.))
                .text_right()
                .text_size(theme::TEXT_LABEL)
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .text_ellipsis()
                .child(format!(
                    "working {:.1} min, waiting {:.1} min",
                    lane.working, lane.waiting
                )),
        )
}

/// The lane's blocks: a spacer and the block itself per block, each with a
/// flex-grow of its minutes — the free width splits in the same proportion
/// as the time line.
fn lane_area(
    lane: &pair_run::Lane,
    end: f64,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    key: &'static str,
) -> Stateful<Div> {
    let mut area = div()
        .id(key)
        .flex()
        .flex_row()
        .flex_1()
        .h(px(20.))
        .rounded(px(5.))
        .overflow_hidden()
        .bg(Hsla::from(rgb(0x03090D)))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert(key.into(), bounds);
            }
        });
    let mut cursor = 0.0f64;
    for block in &lane.blocks {
        // The gap before the block is the waiting time: the dark lane shows
        // through it.
        if block.from > cursor {
            area = area.child(div().flex_grow((block.from - cursor) as f32));
        }
        area = area.child(
            div()
                .flex_grow((block.to - block.from).max(0.0) as f32)
                .min_w(px(2.))
                .rounded(px(3.))
                .bg(step_color(block.step)),
        );
        cursor = cursor.max(block.to);
    }
    if end > cursor {
        area = area.child(div().flex_grow((end - cursor) as f32));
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
        .pb(px(4.))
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
    let mut row = div().id("pair-cards").flex().flex_shrink_0().pb(px(4.));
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
/// for how long, or "waiting" and for how long. When the run is not
/// running, the card says "done".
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

/// What the agent card says: "done" when the run is not running; else the
/// open step and its task for how long, or "waiting" for how long.
fn card_body(screen: &pair_run::Screen, lane: &pair_run::Lane) -> Div {
    let text = if screen.state != pair_run::RunState::Running {
        "done".to_string()
    } else {
        match lane.blocks.iter().find(|block| block.open) {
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
        }
    };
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