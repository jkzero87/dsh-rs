use super::*;

#[gpui_kit::test]
async fn empty_conversation_keeps_controls_inside_the_window(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    assert_regions_inside_window(&capture);
}

#[gpui_kit::test]
async fn missing_theme_files_keep_the_layout(cx: &mut TestAppContext) {
    // Piece 10 step 5: the wallpaper and the sidebar photo load from the
    // theme directory, and the brand mark from the asset source. Point the
    // view at a directory that does not exist so every image falls back;
    // the layout must not move — the fallbacks carry no size of their own.
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.theme_dir = std::path::PathBuf::from("/tmp/dsh-no-such-theme");
            view
        })
    })
    .await;
    assert_regions_inside_window(&capture);
    // The sidebar column and its row region too: with the sidebar open they
    // must stay inside the window even without the frosted photo.
    let bounds = capture.borrow();
    for name in ["sidebar", "session-rows"] {
        let Some(b) = bounds.get(name) else {
            panic!(
                "no bounds captured for `{name}`; captured: {:?}",
                bounds.keys().collect::<Vec<_>>()
            );
        };
        assert!(
            b.origin.x >= px(0.) && b.origin.y >= px(0.),
            "`{name}` starts outside the window: {b:?}"
        );
        assert!(
            b.origin.x + b.size.width <= px(WIDTH)
                && b.origin.y + b.size.height <= px(HEIGHT),
            "`{name}` extends outside the window: {b:?}"
        );
    }
}

/// Wallpaper centred on the chat (Juan 2026-12-24): the wash still covers
/// the sidebar exactly, but the wallpaper layer no longer covers the whole
/// window — with the sidebar open it starts at the sidebar's right edge and
/// reaches the window's right edge, so its middle is the chat column's
/// middle. With the sidebar hidden it covers the whole window again.
#[gpui_kit::test]
async fn wash_covers_sidebar_and_wallpaper_is_centred_on_the_chat(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // Frame 1: the sidebar open — the wallpaper spans the chat area.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    for name in ["sidebar", "wash", "wallpaper", "chat-column"] {
        assert!(
            bounds.contains_key(name),
            "no bounds captured for `{name}`; captured: {:?}",
            bounds.keys().collect::<Vec<_>>()
        );
    }
    let sidebar = bounds["sidebar"];
    let wash = bounds["wash"];
    assert_eq!(
        wash, sidebar,
        "the wash does not cover the sidebar: wash {wash:?}, sidebar {sidebar:?}"
    );
    let wallpaper = bounds["wallpaper"];
    let column = bounds["chat-column"];
    let sidebar_right = sidebar.origin.x + sidebar.size.width;
    assert!(
        (f32::from(wallpaper.origin.x) - f32::from(sidebar_right)).abs() <= 1.,
        "the wallpaper does not start at the sidebar's right edge: \
         wallpaper {wallpaper:?}, sidebar {sidebar:?}"
    );
    assert!(
        (f32::from(wallpaper.origin.x) + f32::from(wallpaper.size.width) - WIDTH).abs() <= 1.,
        "the wallpaper does not reach the window's right edge: {wallpaper:?}"
    );
    let wallpaper_middle = f32::from(wallpaper.origin.x) + f32::from(wallpaper.size.width) / 2.;
    let column_middle = f32::from(column.origin.x) + f32::from(column.size.width) / 2.;
    assert!(
        (wallpaper_middle - column_middle).abs() <= 1.,
        "the wallpaper is not centred on the chat column: \
         wallpaper {wallpaper:?}, column {column:?}"
    );
    drop(bounds);

    // Frame 2: the sidebar hidden — the wallpaper covers the whole window.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.sidebar = false;
            cx.notify();
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let wallpaper = bounds["wallpaper"];
    assert!(
        f32::from(wallpaper.origin.x) <= 1. && f32::from(wallpaper.origin.y) <= 1.,
        "the wallpaper does not start at the window's top-left without the sidebar: {wallpaper:?}"
    );
    assert!(
        (f32::from(wallpaper.origin.x) + f32::from(wallpaper.size.width) - WIDTH).abs() <= 1.
            && (f32::from(wallpaper.origin.y) + f32::from(wallpaper.size.height) - HEIGHT).abs()
                <= 1.,
        "the wallpaper does not cover the whole window without the sidebar: {wallpaper:?}"
    );
}

/// Piece 10 step 5 fix (Juan 2026-12-19), step 6b update: the chat
/// column's wash layer draws in both states, so the photo stays equally
/// calm and does not jump at the first message. Its bounds must equal the
/// chat column's — with an empty transcript and with one item.
#[gpui_kit::test]
async fn chat_wash_covers_the_column_in_both_states(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // Frame 1: empty transcript — the wash covers the chat column.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let wash = bounds
        .get("chat-wash")
        .cloned()
        .expect("no chat-wash bounds with an empty transcript");
    let column = bounds
        .get("chat-column")
        .cloned()
        .expect("no chat-column bounds");
    assert_eq!(
        wash, column,
        "the chat wash does not cover the chat column with an empty transcript: \
         wash {wash:?}, column {column:?}"
    );
    drop(bounds);

    // Frame 2: one item arrives — the wash covers exactly the chat column.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.active_state_mut().unwrap().items.push(Item {
                kind: ItemKind::User,
                text: "hola".into(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            });
            v.scroller.update(cx, |s, cx| s.append(1, cx));
        });
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    let bounds = capture.borrow();
    let wash = bounds
        .get("chat-wash")
        .cloned()
        .expect("no chat-wash bounds after the first item");
    let column = bounds
        .get("chat-column")
        .cloned()
        .expect("no chat-column bounds");
    assert_eq!(
        wash, column,
        "the chat wash does not cover the chat column after the first item: \
         wash {wash:?}, column {column:?}"
    );
}

/// Design task step 3: the reading panel behind the transcript is capped at
/// the default text width plus the gutter and centred in the chat column;
/// when the column is narrower than the panel it fills the column instead.
/// Checked at a wide window — at 960 px the column is only ~720 px, so the
/// panel fills it and centring cannot be observed.
#[gpui_kit::test]
async fn reading_panel_is_centred_and_capped(cx: &mut TestAppContext) {
    const WIDE: f32 = 1700.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDE, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // Sidebar task step 3: the test must not depend on the saved
            // layout.json — the defaults show.
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view
        })
    })
    .await;

    // One item => a reading session => the panel draws.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.active_state_mut().unwrap().items.push(Item {
                kind: ItemKind::User,
                text: "hola".into(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            });
            v.scroller.update(cx, |s, cx| s.append(1, cx));
        });
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    let bounds = capture.borrow();
    let panel = bounds
        .get("chat-panel")
        .cloned()
        .expect("no chat-panel bounds in a reading session");
    let column = bounds
        .get("chat-column")
        .cloned()
        .expect("no chat-column bounds");

    // The panel covers the whole chat area: as wide as the chat column.
    assert!(
        (panel.size.width - column.size.width).abs() <= px(1.),
        "the reading panel is not as wide as the chat column: column {column:?}, \
         panel {panel:?}"
    );
    // And it must sit centred inside the chat column.
    let column_centre = column.origin.x + column.size.width / 2.;
    let panel_centre = panel.origin.x + panel.size.width / 2.;
    assert!(
        (column_centre - panel_centre).abs() < px(2.),
        "the reading panel is not centred in the column: column {column:?}, \
         panel {panel:?}"
    );
}

#[gpui_kit::test]
async fn fifty_items_keep_controls_inside_the_window(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            for i in 0..50 {
                view.active_state_mut().unwrap().items.push(Item {
                    // AssistantText rows without a markdown state render as
                    // empty rows, so this exercises 50 list rows without
                    // needing the markdown text system.
                    kind: if i % 2 == 0 {
                        ItemKind::AssistantText
                    } else {
                        ItemKind::User
                    },
                    text: format!("message {i}"),
                    tool: None,
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
            }
            view.scroller.update(cx, |s, cx| s.append(50, cx));
            view
        })
    })
    .await;
    assert_regions_inside_window(&capture);
}

/// Fix 2 (Juan 2026-12-18): consecutive tool/reasoning rows must sit
/// visually adjacent — at most 6 px of empty space between them, and each
/// row at most 28 px tall. The registry MessageScroller hardcodes `pb_8`
/// (32 px bottom padding) on every non-last row wrapper; before the
/// `with_row_style` override this failed with a 36 px gap (32 px padding
/// plus the 4 px row margin).
#[gpui_kit::test]
async fn tool_and_reasoning_rows_stay_visually_adjacent(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            for i in 0..6 {
                view.active_state_mut().unwrap().items.push(Item {
                    kind: if i % 2 == 0 {
                        ItemKind::ToolCall
                    } else {
                        ItemKind::Reasoning
                    },
                    text: format!("reasoning line {i}"),
                    tool: if i % 2 == 0 {
                        Some(ToolInfo {
                            name: "write".into(),
                            args: format!("\"scratch/file{i}.txt\""),
                            status: ToolStatus::Ok,
                            result_note: None,
                            background: false,
                            job: None,
                            file: None,
                            edit: None,
                            started_at: None,
                            duration_ms: None,
                        })
                    } else {
                        None
                    },
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
            }
            view.scroller.update(cx, |s, cx| s.append(6, cx));
            view
        })
    })
    .await;

    let bounds = capture.borrow();
    let rows: Vec<(f32, f32)> = (0..6)
        .map(|i| {
            let b = bounds
                .get(&format!("row-{i}"))
                .unwrap_or_else(|| panic!("no bounds captured for row {i}"));
            let top = f32::from(b.origin.y);
            (top, top + f32::from(b.size.height))
        })
        .collect();
    for (i, (top, bottom)) in rows.iter().enumerate() {
        assert!(
            bottom - top <= 28.0,
            "row {i} is {} px tall, over the 28 px cap",
            bottom - top
        );
    }
    for pair in rows.windows(2) {
        let gap = pair[1].0 - pair[0].1;
        assert!(
            gap <= 6.0,
            "consecutive rows have {} px of space between them, over the 6 px cap",
            gap
        );
    }
}

/// Tool call time piece 2: epoch milliseconds `millis` before now — a
/// made-up start time for a running call, so the draw measures a fixed
/// duration whatever the wall clock says.
fn ms_ago(millis: u64) -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_millis() as u64
        - millis
}

/// Tool call time piece 2: the time text sits at the tool row's right end
/// — muted, inside the row, and never covering the command: the argument
/// (flex_1, ellipsis) is cut before it. Fixed made-up times: the first
/// call started 12 s ago, so the draw measures "12 s" whatever the wall
/// clock says; the second call started 4 s ago and draws no time. The row
/// itself stays inside the window, so the command is cut, not overflowing.
async fn check_tool_time_at_right_end(cx: &mut TestAppContext, width: f32) {
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, width, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            let command = format!(
                "grep -rn \"{}\" crates/ app/ 2>/dev/null | head",
                "fn target_env".repeat(40)
            );
            let st = view.active_state_mut().unwrap();
            for started_at_ms in [12_000u64, 4_000] {
                st.items.push(Item {
                    kind: ItemKind::ToolCall,
                    text: String::new(),
                    tool: Some(ToolInfo {
                        name: "bash".into(),
                        args: command.clone(),
                        status: ToolStatus::Running,
                        result_note: None,
                        background: false,
                        job: None,
                        file: None,
                        edit: None,
                        started_at: Some(ms_ago(started_at_ms)),
                        duration_ms: None,
                    }),
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
            }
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
    let row = bounds
        .get("row-0")
        .cloned()
        .expect("no bounds captured for row 0");
    let arg = bounds
        .get("tool-arg-0")
        .cloned()
        .expect("no bounds captured for the argument");
    let time = bounds
        .get("tool-time-0")
        .cloned()
        .expect("no bounds captured for the time");
    // The 12 s time is drawn, inside the row, and at its right end: the
    // argument ends at or before it, and it ends at or before the row.
    assert!(
        time.size.width > px(0.),
        "the 12 s time collapsed to zero size: {time:?}"
    );
    assert!(
        time.origin.x + time.size.width <= row.origin.x + row.size.width + px(0.5),
        "the time leaves the row at {width} px: time {time:?}, row {row:?}"
    );
    assert!(
        arg.origin.x + arg.size.width <= time.origin.x + px(0.5),
        "the time covers the command at {width} px: arg {arg:?}, time {time:?}"
    );
    // The row stays inside the window: the command is cut before the time,
    // never pushed past the edge.
    assert!(
        row.origin.x + row.size.width <= px(width) + px(0.5),
        "the row overflows the {width} px window: {row:?}"
    );
    // The second call runs under 5 s: its time div draws nothing.
    let time2 = bounds
        .get("tool-time-1")
        .cloned()
        .expect("no bounds captured for the second row's time");
    assert_eq!(
        time2.size.width,
        px(0.),
        "a call running under 5 s draws no time: {time2:?}"
    );
}

#[gpui_kit::test]
async fn tool_time_sits_inside_the_row_at_1000_px(cx: &mut TestAppContext) {
    check_tool_time_at_right_end(cx, 1000.).await;
}

#[gpui_kit::test]
async fn tool_time_cuts_the_command_at_600_px(cx: &mut TestAppContext) {
    check_tool_time_at_right_end(cx, 600.).await;
}

/// The 2026-12-26 task: no loop alive while the needle is still — the
/// loop exits at its next wake when no turn runs and the needle rests on
/// its target (`abs(target - x) < 0.3` and `abs(v) < 0.5`).
#[gpui_kit::test]
async fn no_needle_loop_alive_once_the_finished_needle_is_still(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // A finished session: no turn runs and the needle rests on its
    // target — 0, no rate yet. The loop starts as a turn's start would;
    // its next wake must find the needle still and exit.
    cx.update(|app| {
        view.update(app, |v, cx| {
            assert!(!v.needle_loop_alive, "no loop before it starts");
            v.ensure_needle_loop(cx);
            assert!(v.needle_loop_alive, "the loop starts with the turn");
        })
    });
    cx.run_until_parked();
    // The kit runs the background clock, so the tick does not fire on its
    // own: advance it past one needle tick.
    cx.executor().advance_clock(crate::NEEDLE_TICK);
    cx.run_until_parked();
    cx.update(|app| {
        view.update(app, |v, _| {
            assert!(
                !v.needle_loop_alive,
                "no loop may be alive while the needle is still"
            );
            assert_eq!(v.needle.x, 0.0, "the needle rests on its target");
            assert_eq!(v.needle.v, 0.0, "and at rest");
        })
    });
}

/// The 2026-12-26 task: the ignition sweep — title_status going from a
/// state that is not Up to Up starts it (and the needle loop with it);
/// the first read since the window opened does not.
#[gpui_kit::test]
async fn the_ignition_sweep_starts_on_not_up_to_up(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    let up = || crate::title_status::ModelState::Up {
        model: "qwen4-35b-a3b-nvfp4".into(),
        engine: "Rust engine".into(),
        model_file: None,
        cards: None,
        context: None,
    };

    // The first read since the window opened sets the baseline: the
    // window simply opens with the model up — no ignition to show.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.note_model_state(&up(), cx);
            assert!(v.needle_sweep.is_none(), "the first read must not sweep");
        })
    });

    // Not Up -> Up: the sweep starts, and with it the needle loop.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.title_status = Some(crate::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: crate::title_status::ModelState::NotAnswering,
                separate: false,
            });
            v.note_model_state(&up(), cx);
            assert!(v.needle_sweep.is_some(), "not Up -> Up must sweep");
            assert!(v.needle_loop_alive, "the sweep starts the needle loop");
        })
    });

    // Up -> Up: no second sweep while the model stays up.
    cx.update(|app| {
        view.update(app, |v, cx| {
            if let Some(status) = &mut v.title_status {
                status.model = up();
            }
            v.needle_sweep = None;
            v.needle_loop_alive = false;
            v.note_model_state(&up(), cx);
            assert!(v.needle_sweep.is_none(), "Up -> Up must not sweep");
        })
    });
}

/// The 2026-12-26 task: the needle rests at 0 while a turn runs and the
/// model writes nothing — no live rate, no sweep, the needle still — and no
/// loop is left alive. New deltas bring the live rate back: the target
/// rises above 0 and the needle follows, the loop starting again with the
/// delta.
#[gpui_kit::test]
async fn the_needle_rests_at_zero_while_a_turn_runs_without_deltas(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // A turn runs, but the model writes nothing: no deltas, so no live rate.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            v.on_server_msg(status_notification(&id, "running"), cx);
            assert!(v.active_running(), "the turn did not run");
            // The loop starts as a turn's start would.
            v.ensure_needle_loop(cx);
        })
    });
    cx.run_until_parked();
    // Advance past one needle tick: with no live rate and no sweep the
    // needle is still at its target (0), so the loop exits — also while a
    // turn runs.
    cx.executor().advance_clock(crate::NEEDLE_TICK);
    cx.run_until_parked();
    cx.update(|app| {
        view.update(app, |v, _| {
            assert!(
                !v.needle_loop_alive,
                "a loop stayed alive while the turn ran without deltas"
            );
            assert_eq!(v.needle.x, 0.0, "the needle did not rest at 0");
            assert_eq!(v.needle.v, 0.0, "the needle did not come to rest");
        })
    });

    // New deltas: two 300 ms apart, the newest just now — the window spans
    // past the 200 ms floor and the last delta is fresh, so the live rate
    // appears and the target rises above 0.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let now = Instant::now();
            let chat = v.active_chat_mut().expect("the chat");
            chat.state.apply_delta(
                1,
                "text",
                &"a".repeat(120),
                now - Duration::from_millis(300),
            );
            chat.state.apply_delta(1, "text", &"a".repeat(120), now);
            let live = chat
                .state
                .live_rate(now)
                .expect("a live rate with fresh deltas");
            assert!(live > 0.0, "the live rate did not rise: {live}");
            // The next delta starts the loop again.
            v.refresh_needle(cx);
            assert!(v.needle_loop_alive, "the deltas did not restart the loop");
        })
    });

    // The needle rises toward its target.
    cx.executor().advance_clock(crate::NEEDLE_TICK);
    cx.run_until_parked();
    cx.executor().advance_clock(crate::NEEDLE_TICK);
    cx.run_until_parked();
    cx.update(|app| {
        view.update(app, |v, _| {
            assert!(
                v.needle.x > 0.0,
                "the needle did not rise with the deltas: {}",
                v.needle.x
            );
        })
    });
}

/// The 2026-12-26 task: the number under the needle — the real rate
/// while writing, the needle's own `x` while falling. The live rate takes
/// `now` as an argument, so the test moves the clock instead of sleeping:
/// 700 ms after the last delta the stream has paused and the live rate is
/// gone — but the session has a finished step's rate, so the number is
/// not "—": it follows the needle down.
#[gpui_kit::test]
async fn the_number_is_the_real_rate_while_writing_and_x_while_falling(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    cx.update(|app| {
        view.update(app, |v, _| {
            let t0 = Instant::now();
            {
                let chat = v.active_chat_mut().expect("the chat");
                // A finished step's rate: the number never reads "—" once
                // a step has finished.
                chat.state.tok_per_s = Some(200);
                chat.state.apply_delta(
                    1,
                    "text",
                    &"a".repeat(120),
                    t0 - Duration::from_millis(300),
                );
                chat.state.apply_delta(1, "text", &"a".repeat(120), t0);
            }
            // While writing: the number is the real rate — the target.
            let live = v
                .active_live_rate(t0)
                .expect("a live rate with fresh deltas");
            v.refresh_needle_number(t0, true);
            assert_eq!(
                v.needle_number,
                Some(live.round().max(0.0) as u32),
                "while writing the number is the real rate: {:?}",
                v.needle_number
            );
            // The stream pauses: 700 ms after the last delta the live
            // rate is gone.
            let paused = t0
                .checked_add(Duration::from_millis(700))
                .expect("the clock still moves");
            assert!(
                v.active_live_rate(paused).is_none(),
                "the live rate survived a 700 ms pause"
            );
            // While falling: the number is the needle's own `x`, rounded.
            v.needle.x = 150.0;
            v.needle.v = 0.0;
            v.refresh_needle_number(paused, true);
            assert_eq!(
                v.needle_number,
                Some(150),
                "while falling the number is the needle's x: {:?}",
                v.needle_number
            );
        })
    });
}

/// The 2026-12-26 task: a needle tick does not render the chat — the tick
/// updates the needle's view and notifies it, and the chat, cached behind,
/// is reused. A text delta still renders the chat: the delta path notifies
/// the chat itself. In test mode every notify draws the window at once (the
/// test app flushes effects and draws dirty windows), so each tick's draw
/// reuses the cached chat.
#[gpui_kit::test]
async fn a_needle_tick_does_not_render_the_chat_view(cx: &mut TestAppContext) {
    let (view, needle, handle) = open_shell_view(cx, 1700., 800.).await;

    // One frame: the wide dock's gauge draws and the needle sits on top.
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the wide dock's gauge with nothing over it must be on top"
    );

    // Drain the window's startup one-shots before the needle loop starts:
    // the gauge face image's loading-delay notify (gpui spawns a 200 ms-
    // delayed notify of the current view while the image is still pending,
    // and the test window carries no asset source) and anything else that
    // draws once at open. They are not the ticks'. Advance and drain until
    // the chat's render count is stable, so no startup frame is left.
    let mut last = u64::MAX;
    let mut stable = 0;
    let mut drained = 0;
    for it in 0..300 {
        drained = it + 1;
        cx.executor().advance_clock(crate::NEEDLE_TICK);
        cx.run_until_parked();
        let rc = cx.update(|app| view.read(app).render_count);
        stable = if rc == last { stable + 1 } else { 0 };
        last = rc;
        // A minimum drain first, so a delayed one-shot (the image's
        // loading delay lands hundreds of ms in) has fired before the
        // stability check can stop it; then stability, so nothing is left.
        if stable >= 10 && drained >= 80 {
            break;
        }
    }
    assert!(
        stable >= 10 && drained >= 80,
        "the chat's render count never settled: the window keeps drawing"
    );
    cx.update(|app| {
        view.update(app, |v, _| {
            // Count from here: the ticks must not add a single chat render.
            v.render_count = 0;
        })
    });

    // A live rate: two deltas 300 ms apart, the newest just now — the
    // window spans past the 200 ms floor, so the needle's target rises
    // above 0 and the loop runs.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let now = Instant::now();
            let chat = v.active_chat_mut().expect("the chat");
            // The yin-yang task: the turn runs, so the ticks advance the
            // symbol's angle — the view on top draws it turning.
            chat.running = true;
            chat.state.apply_delta(
                1,
                "text",
                &"a".repeat(120),
                now - Duration::from_millis(300),
            );
            chat.state.apply_delta(1, "text", &"a".repeat(120), now);
            v.refresh_needle(cx);
            assert!(v.needle_loop_alive, "the deltas did not start the loop");
        })
    });

    // The window's own one-shot that lands a couple of hundred ms in — the
    // gauge face image's loading-delay notify (the test window carries no
    // asset source, so the image stays pending and gpui notifies the
    // current view once) — fires here, before the count starts. Drain past
    // it. The live rate's 600 ms pause still has headroom: 22 + 13 ticks
    // is 560 ms.
    for _ in 0..22 {
        cx.executor().advance_clock(crate::NEEDLE_TICK);
        cx.run_until_parked();
    }
    cx.update(|app| {
        view.update(app, |v, _| {
            // Count from here: the ticks must not add a single chat render.
            v.render_count = 0;
        })
    });

    // The measured ticks: the loop wakes, advances the needle, notifies
    // the needle's view — not the chat.
    for _ in 0..13 {
        cx.executor().advance_clock(crate::NEEDLE_TICK);
        cx.run_until_parked();
    }
    let renders = cx.update(|app| view.read(app).render_count);
    assert_eq!(
        renders, 0,
        "13 needle ticks rendered the chat {renders} times; it must render it 0 times"
    );
    // The yin-yang task: the ticks advanced the symbol's angle, and the
    // view on top holds it — the chat never rendered, so the view got the
    // angle from the tick's push alone.
    let angle = cx.update(|app| needle.read(app).yinyang_angle);
    assert!(
        angle > 0.0,
        "13 ticks did not advance the symbol's angle on the view on top: {angle}"
    );

    // A text delta still renders the chat: the delta path notifies it.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            v.on_server_msg(
                ServerMsg::Notification {
                    method: "session.delta".into(),
                    params: serde_json::json!({
                        "sessionId": id,
                        "step": 2,
                        "kind": "text",
                        "text": "b".repeat(120),
                    }),
                },
                cx,
            );
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    let renders = cx.update(|app| view.read(app).render_count);
    assert_eq!(
        renders, 1,
        "a text delta must render the chat once more, got {renders}"
    );
}

/// The yin-yang task (Juan 2026-12-28): when the needle loop stops, the
/// symbol stays at the same angle in both views — the view on top holds
/// the angle its last tick pushed and ChatView holds the same one, so no
/// frame jumps back. The turn runs, the ticks advance the angle, the turn
/// ends, the loop exits at its next wake: both views hold one angle.
#[gpui_kit::test]
async fn the_symbol_holds_the_same_angle_when_the_loop_stops(cx: &mut TestAppContext) {
    let (view, needle, handle) = open_shell_view(cx, 1700., 800.).await;

    // One frame: the wide dock's gauge draws and the needle sits on top.
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the wide dock's gauge with nothing over it must be on top"
    );

    // A turn runs and the ignition sweep keeps the loop alive while the
    // ticks advance the symbol's angle — the sweep's target stays near 0
    // for the test's real time, so the needle rests under it.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.active_chat_mut().expect("the chat").running = true;
            v.needle_sweep = Some(Instant::now());
            v.ensure_needle_loop(cx);
        })
    });
    for _ in 0..13 {
        cx.executor().advance_clock(crate::NEEDLE_TICK);
        cx.run_until_parked();
    }
    let advanced = cx.update(|app| view.read(app).yinyang_angle);
    assert!(
        advanced > 0.0,
        "the ticks did not advance the angle while the turn ran: {advanced}"
    );

    // The turn and the sweep end: the next wake finds the needle still
    // and the loop exits — its last tick pushed the angle it left behind.
    cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat_mut().expect("the chat").running = false;
            v.needle_sweep = None;
            // The needle rests on its target whatever the sweep's short
            // rise left it at, so the loop exits on the next wake with no
            // wait on real time.
            v.needle.x = 0.0;
            v.needle.v = 0.0;
        })
    });
    cx.executor().advance_clock(crate::NEEDLE_TICK);
    cx.run_until_parked();
    cx.update(|app| {
        view.update(app, |v, _| {
            assert!(
                !v.needle_loop_alive,
                "the loop must exit with no turn running and the needle still"
            );
        })
    });

    // Both views hold the same angle: no jump back.
    let (chat_angle, top_angle) = cx.update(|app| {
        (
            view.read(app).yinyang_angle,
            needle.read(app).yinyang_angle,
        )
    });
    assert_eq!(
        chat_angle, top_angle,
        "the views hold different angles: chat {chat_angle}, top {top_angle}"
    );
    assert!(chat_angle > 0.0, "the angle must have advanced while it ran");
}

/// Settings fix (Juan 2026-12-24): a dragged reading width matches none of
/// the three buttons, so the row shows a fourth "Custom …" button, lit; a
/// width among the three (960) shows no fourth button.
#[gpui_kit::test]
async fn a_dragged_reading_width_shows_the_custom_button_and_960_does_not(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    // The tall window keeps the whole card on screen, the Look row included.
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.settings_open = true;
            view.reading_width_pref = Some(840.8);
            view
        })
    })
    .await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("settings-reading-width-custom").is_some(),
            "a dragged reading width must show the custom button"
        );
    })
    .unwrap();

    // 960 matches Medium: no fourth button.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| v.reading_width_pref = Some(960.0));
        window.render_frame(cx);
        assert!(
            window.try_find("settings-reading-width-custom").is_none(),
            "960 matches Medium: the custom button must not show"
        );
    })
    .unwrap();
}

/// Chip-height task (Juan 2026-12-25): a valid grey PNG of `w` x `h`. The
/// test measures bubbles and an image whose decode fails has no size of
/// its own, so the fixture must decode. Written by hand — signature, IHDR,
/// one IDAT of stored (uncompressed) deflate blocks and IEND — the bytes
/// the `image` crate reads.
fn gray_png(w: usize, h: usize) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut table = [0u32; 256];
        for (index, slot) in table.iter_mut().enumerate() {
            let mut value = index as u32;
            for _ in 0..8 {
                value = if value & 1 != 0 {
                    0xEDB8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
            }
            *slot = value;
        }
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in bytes {
            crc = table[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
        }
        crc ^ 0xFFFF_FFFF
    }
    fn chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        let mut typed = kind.to_vec();
        typed.extend_from_slice(data);
        out.extend_from_slice(&crc32(&typed).to_be_bytes());
        out
    }
    fn zlib_stored(raw: &[u8]) -> Vec<u8> {
        // zlib header 0x78 0x01: deflate, 32K window, and the check byte
        // works out — (0x78 * 256 + 0x01) % 31 == 0.
        let mut out = vec![0x78, 0x01];
        let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
        for (number, block) in blocks.iter().enumerate() {
            // BFINAL only on the last block.
            out.push(if number + 1 == blocks.len() { 0x01 } else { 0x00 });
            let len = block.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(block);
        }
        // The Adler-32 of the raw data, big-endian.
        let mut a = 1u32;
        let mut b = 0u32;
        for &byte in raw {
            a = (a + byte as u32) % 65_521;
            b = (b + a) % 65_521;
        }
        out.extend_from_slice(&(b << 16 | a).to_be_bytes());
        out
    }
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    // Bit depth 8, colour type 0 (grey), the rest plain.
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
    png.extend_from_slice(&chunk(*b"IHDR", &ihdr));
    let mut raw = Vec::with_capacity(h * (w + 1));
    for _ in 0..h {
        raw.push(0); // filter: none
        raw.extend(std::iter::repeat_n(0x80u8, w));
    }
    png.extend_from_slice(&chunk(*b"IDAT", &zlib_stored(&raw)));
    png.extend_from_slice(&chunk(*b"IEND", &[]));
    png
}

/// Chip-height task (Juan 2026-12-25): a file chip beside an image keeps
/// its own height — the attachments row aligns its children at the bottom
/// — so the chip's height is the same as in the message with only the
/// file, and it sits at the image's bottom edge.
#[gpui_kit::test]
async fn the_file_chip_keeps_its_height_beside_an_image(cx: &mut TestAppContext) {
    // A real 120x80 image, taller than the chip, so a stretch would show.
    let dir = images_dir().expect("the images folder");
    std::fs::create_dir_all(&dir).expect("create the images folder");
    let image_name = format!("zz-chip-height-{}.png", std::process::id());
    std::fs::write(dir.join(&image_name), gray_png(120, 80))
        .expect("write the png fixture");
    // The files: the chip needs the path only.
    std::fs::create_dir_all(CWD).expect("create the test dir");
    let file_with_image = format!("{CWD}/chip-with-image.txt");
    let file_only = format!("{CWD}/chip-only.txt");
    std::fs::write(&file_with_image, "one\n").expect("write the fixture");
    std::fs::write(&file_only, "two\n").expect("write the fixture");

    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            {
                let chat = view.active_chat_mut().expect("the session");
                chat.folder = Some(CWD.to_string());
            }
            let state = view.active_state_mut().unwrap();
            // Turn 1: one image and one file in the same message.
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": format!(
                              "with the image\n\n[image: {image_name}] [file: {file_with_image}]") } ] }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/end", "seq": 3, "time": "2026-12-25T00:00:00Z",
                "data": {}
            })));
            // Turn 2: the file alone — the chip's natural height.
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 4, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 2 }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 5, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 2, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": format!(
                              "only the file\n\n[file: {file_only}]") } ] }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/end", "seq": 6, "time": "2026-12-25T00:00:00Z",
                "data": {}
            })));
            // The virtual list draws as many rows as the scroller knows:
            // reset to the two messages and sit at the live edge, the way
            // a resumed session does.
            view.scroller.update(cx, |s, cx| {
                s.reset(2, cx);
                s.scroll_to_end(cx);
            });
            view
        })
    })
    .await;

    // The first frame registers the image's load; park the background
    // executor so the decode finishes, then draw again and the bubble
    // measures with the image's real height.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.executor().run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    let bounds = capture.borrow();
    let chip = bounds
        .get("file-chip-0")
        .cloned()
        .expect("the image message's chip drew no bounds");
    let chip_alone = bounds
        .get("file-chip-1")
        .cloned()
        .expect("the file-only message's chip drew no bounds");
    drop(bounds);
    assert_eq!(
        chip.size.height,
        chip_alone.size.height,
        "the chip changed height beside the image: {chip:?}, alone {chip_alone:?}"
    );
}

/// The 2026-12-26 task STEP 1, scenario b: the needle sibling — it draws
/// the needle polygon, the rate number and the hub cap over the gauge's
/// bounds; the face, the average mark, the odometer and the column stay in
/// ChatView. It holds what it draws: the drawn rate `x` (the tremble added
/// only at draw time), the number, the tremble's amplitude and time, and
/// the gauge's bounds, set from the probe after the first frame.
struct NeedleCostView {
    x: f32,
    number: Option<u32>,
    tremble_amp: f32,
    tremble_t: f32,
    origin: Point<Pixels>,
}

impl Render for NeedleCostView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let drawn = self.x + crate::gauge::tremble(self.tremble_t, self.tremble_amp);
        let angle = crate::gauge::needle_angle(drawn);
        // The needle polygon as gauge.rs builds it: offsets from the
        // centre, rotated by the angle, placed in the 200 x 200 box.
        let pts: Vec<Point<Pixels>> = [
            (0.0, -76.0),
            (3.0, 0.0),
            (2.0, 9.0),
            (-2.0, 9.0),
            (-3.0, 0.0),
        ]
        .iter()
        .map(|&(x, y)| {
            let (rx, ry) = crate::gauge::rotate_point(x, y, angle);
            point(px(100. + rx), px(100. + ry))
        })
        .collect();
        let needle_el = canvas(
            move |_, _, _| {},
            move |bounds, _state, window, _| {
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                let mut builder = PathBuilder::fill();
                for (i, p) in pts.iter().enumerate() {
                    let wp = point(px(ox + f32::from(p.x)), px(oy + f32::from(p.y)));
                    if i == 0 {
                        builder.move_to(wp);
                    } else {
                        builder.line_to(wp);
                    }
                }
                builder.close();
                if let Ok(path) = builder.build() {
                    window.paint_path(path, crate::theme::gauge_needle());
                }
            },
        )
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .w(px(200.))
        .h(px(200.));

        // The number, as the gauge draws it: bold 22 px, centred, baseline
        // y=130 — "—" with no rate yet.
        let ts = window.text_system();
        let mut rate_font = font(crate::theme::DOSSIS_FAMILY);
        rate_font.weight = FontWeight::BOLD;
        let rate_lh = px(30.);
        let rate_font_id = ts.resolve_font(&rate_font);
        let rate_baseline = crate::gauge::text_baseline(
            f32::from(ts.ascent(rate_font_id, px(22.))),
            f32::from(ts.descent(rate_font_id, px(22.))),
            f32::from(rate_lh),
        );
        let rate_str = self
            .number
            .map(|n| n.to_string())
            .unwrap_or_else(|| "\u{2014}".to_string());
        let rate_el = div()
            .absolute()
            .top(px(130. - rate_baseline))
            .left(px(0.))
            .w(px(200.))
            .h(rate_lh)
            .text_center()
            .whitespace_nowrap()
            .font_family(crate::theme::DOSSIS_FAMILY)
            .font_weight(FontWeight::BOLD)
            .text_size(px(22.))
            .line_height(rate_lh)
            .text_color(crate::theme::gauge_text())
            .child(rate_str);

        // The hub cap, 24 x 24 at (88, 88), over the needle's pivot.
        let cap_el = img("gauge_cap.png")
            .absolute()
            .top(px(88.))
            .left(px(88.))
            .w(px(24.))
            .h(px(24.));

        div()
            .absolute()
            .top(self.origin.y)
            .left(self.origin.x)
            .w(px(200.))
            .h(px(200.))
            .child(needle_el)
            .child(rate_el)
            .child(cap_el)
    }
}

/// The 2026-12-26 task STEP 1, scenario b: the small test shell — the
/// future `WindowShell`'s shape: ChatView cached at full size, the needle
/// sibling over it, painted after it.
struct NeedleCostShell {
    chat: Entity<ChatView>,
    needle: Entity<NeedleCostView>,
}

impl Render for NeedleCostShell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .child(
                self.chat
                    .clone()
                    .cached(StyleRefinement::default().size_full()),
            )
            .child(self.needle.clone())
    }
}

/// The 2026-12-26 task STEP 1: the cost of one needle tick, two ways — the
/// measurement that decides whether the needle gets its own view.
/// `#[ignore]`d like `frame_cost`: run it with
/// `cargo test --release -p dsh-app needle_frame_cost -- --ignored --nocapture`.
///
/// The setup is `frame_cost`'s at 263 rows: 1700x800, 60 transcript items,
/// 263 sidebar rows; 20 frames of warm-up, then 200 frames with a notify
/// before each one; the median frame time in ms.
///
/// The frame driver is `window.draw(cx).clear(cx)`, not `render_frame`:
/// `render_frame` calls `Window::refresh` first, and refresh sets the
/// `refreshing` flag that `prepaint_view`'s cache-hit branch rejects — with
/// it, a cached view re-renders every frame no matter what is dirty. The
/// real app draws a notify-driven frame the same way this test does: the
/// frame-request handler in `window.rs` calls `window.refresh` only on
/// `force_render` (GPU device recovery), so a tick's frame runs with
/// `refreshing` false and the cached sibling is reused. Both scenarios run
/// on the same driver; only who is notified differs.
///
/// a) today: the tick notifies ChatView, the window's root, so every frame
///    rebuilds the whole window.
/// b) the test shell above — ChatView cached, the sibling notified — and
///    the tick notifies only the sibling. ChatView's render count over the
///    200 frames must be 0.
///
/// The rule, fixed before measuring: b costs at most half of a. If it does
/// not, the split is discarded: the test stays, both figures and the word
/// "discarded" go into RESULTS.md, and STEP 2 is skipped.
#[ignore]
#[gpui_kit::test]
async fn needle_frame_cost(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;

    fn set_rows(cx: &mut TestAppContext, view: &Entity<ChatView>, n: usize) {
        cx.update(|app| {
            view.update(app, |v, _| {
                v.rows = (0..n)
                    .map(|i| SessionRow {
                        id: format!("session-{i}"),
                        label: format!("Session {i}"),
                        cwd: CWD.into(),
                        updated: i as u64,
                        running: false,
                        waiting_approval: false,
                        last_end: "completed".into(),
                        worked_ms: 0,
                        turns: 1,
                        files_changed: None,
                        added: None,
                        removed: None,
                        archived: false,
                    })
                    .collect();
            });
        });
    }

    fn median(mut times: Vec<f64>) -> f64 {
        times.sort_by(|a, b| a.total_cmp(b));
        times[times.len() / 2]
    }

    // --- a) today: the tick notifies ChatView, the window's root. ---
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // 60 transcript items — the same empty rows `frame_cost` uses.
            for i in 0..60 {
                view.active_state_mut().unwrap().items.push(Item {
                    kind: if i % 2 == 0 {
                        ItemKind::AssistantText
                    } else {
                        ItemKind::User
                    },
                    text: format!("message {i}"),
                    tool: None,
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
            }
            view.scroller.update(cx, |s, cx| s.append(60, cx));
            view
        })
    })
    .await;
    set_rows(cx, &view, 263);

    let mut times_a: Vec<f64> = Vec::new();
    for _ in 0..20 {
        cx.update(|app| {
            view.update(app, |_, cx| cx.notify());
        });
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }
    for _ in 0..200 {
        cx.update(|app| {
            view.update(app, |_, cx| cx.notify());
        });
        let elapsed = cx
            .update_window(handle, |_, window, cx| {
                let start = Instant::now();
                window.draw(cx).clear(cx);
                start.elapsed()
            })
            .unwrap();
        times_a.push(elapsed.as_secs_f64() * 1000.0);
    }
    let a = median(times_a);

    // --- b) the shell: ChatView cached, the needle sibling notified. ---
    let capture_b = probe();
    let cap_b = capture_b.clone();
    type Slot = Rc<RefCell<Option<(Entity<ChatView>, Entity<NeedleCostView>)>>>;
    let slot: Slot = Rc::new(RefCell::new(None));
    let s = slot.clone();
    let (shell_handle, _content) = cx
        .update(move |cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(W), px(H)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    let chat: Entity<ChatView> = cx.new(|cx| {
                        let mut view = ChatView::new(window, cx, None, CWD.into(), cap_b.clone());
                        for i in 0..60 {
                            view.active_state_mut().unwrap().items.push(Item {
                                kind: if i % 2 == 0 {
                                    ItemKind::AssistantText
                                } else {
                                    ItemKind::User
                                },
                                text: format!("message {i}"),
                                tool: None,
                                open: false,
                                approval: None,
                                changes: None,
                                time: None,
                            });
                        }
                        view.scroller.update(cx, |s, cx| s.append(60, cx));
                        view
                    });
                    let needle = cx.new(|_| NeedleCostView {
                        x: 200.0,
                        number: Some(200),
                        tremble_amp: 2.5,
                        tremble_t: 0.0,
                        origin: Default::default(),
                    });
                    *s.borrow_mut() = Some((chat.clone(), needle.clone()));
                    cx.new(|_| NeedleCostShell { chat, needle })
                },
            )
        })
        .await
        .expect("open the shell window");
    let (chat_b, needle) = slot.borrow().as_ref().expect("the shell was built").clone();

    // One frame: the probe carries the gauge's bounds, which place the
    // sibling over it; then the 263 rows land, as in scenario a.
    cx.update_window(shell_handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    let gauge = capture_b
        .borrow()
        .get("speed-gauge")
        .cloned()
        .expect("no speed-gauge bounds captured");
    cx.update(|app| {
        needle.update(app, |n, _| n.origin = gauge.origin);
    });
    set_rows(cx, &chat_b, 263);
    // One more frame with ChatView notified: the frame the cache then holds
    // must carry the 263 rows, as scenario a's frames do.
    cx.update(|app| {
        chat_b.update(app, |_, cx| cx.notify());
    });
    cx.update_window(shell_handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();

    let mut times_b: Vec<f64> = Vec::new();
    for _ in 0..20 {
        cx.update(|app| {
            needle.update(app, |n, cx| {
                n.tremble_t += 0.016;
                cx.notify();
            });
        });
        cx.update_window(shell_handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }
    // The measured frames: ChatView's render count resets to zero here.
    cx.update(|app| {
        chat_b.update(app, |v, _| v.render_count = 0);
    });
    for _ in 0..200 {
        cx.update(|app| {
            needle.update(app, |n, cx| {
                n.tremble_t += 0.016;
                cx.notify();
            });
        });
        let elapsed = cx
            .update_window(shell_handle, |_, window, cx| {
                let start = Instant::now();
                window.draw(cx).clear(cx);
                start.elapsed()
            })
            .unwrap();
        times_b.push(elapsed.as_secs_f64() * 1000.0);
    }
    let renders = cx.update(|app| chat_b.read(app).render_count);
    let b = median(times_b);

    println!("needle_frame_cost a (notify ChatView): median frame {a:.2} ms");
    println!("needle_frame_cost b (notify the sibling): median frame {b:.2} ms");
    assert_eq!(
        renders, 0,
        "ChatView rendered {renders} times during the 200 frames of b"
    );
    if b <= a / 2.0 {
        println!(
            "needle_frame_cost rule passed: b {b:.2} ms <= a/2 {:.2} ms",
            a / 2.0
        );
    } else {
        println!(
            "needle_frame_cost rule failed: b {b:.2} ms > a/2 {:.2} ms — discarded",
            a / 2.0
        );
    }
}

// ---------------------------------------------------------------------------
// The 2026-12-26 lamp repair: the cycle restart, the stale answer and the
// hung engine.
// ---------------------------------------------------------------------------

/// Code blocks task: every fenced code block of a reply carries a copy
/// button; a click on it leaves that block's exact text in the clipboard —
/// no fences, no language name, no added final newline. Two blocks in one
/// reply copy their own text.
#[gpui_kit::test]
async fn each_code_block_copies_its_own_text(cx: &mut TestAppContext) {
    let md = "run this:\n\n```txt\nALPHA\n```\n\nthen:\n\n```txt\nBETA\n```\n";
    // The button's id carries the block's span, which starts at the fence
    // line; the test knows where the two fences are.
    let fences: Vec<usize> = md.match_indices("```txt").map(|(i, _)| i).collect();
    assert_eq!(fences.len(), 2, "the markdown must carry two fences");
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            {
                let chat = view.active_chat_mut().expect("the session");
                chat.state.items.push(Item {
                    kind: ItemKind::AssistantText,
                    text: md.to_string(),
                    tool: None,
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
                let ts =
                    cx.new(|cx| gpui_kit::component::text::TextViewState::markdown(&md, cx));
                chat.text_states.insert(0, ts);
            }
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;

    // One click per button; the clipboard carries that block's text and
    // nothing else — the block's content only, no trailing newline.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(format!("copy-code-{}", fences[0]), cx);
    })
    .unwrap();
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(
        copied.as_deref(),
        Some("ALPHA"),
        "the first block did not copy its own text"
    );

    cx.update_window(handle, |_, window, cx| {
        window.click(format!("copy-code-{}", fences[1]), cx);
    })
    .unwrap();
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(
        copied.as_deref(),
        Some("BETA"),
        "the second block did not copy its own text"
    );
}

/// Code blocks task: a multi-line command with quotes, `$` and `\` is
/// copied byte for byte — the fences, the language name and the newline
/// before the closing fence are not part of the copy.
#[gpui_kit::test]
async fn a_multiline_command_is_copied_byte_for_byte(cx: &mut TestAppContext) {
    let command = "echo \"cost: \\$5 \\\\ done\"\nawk '{print $1 \"\\t\" $2}' data.tsv";
    let md = format!("try:\n\n```bash\n{command}\n```\n");
    let fence_at = md.find("```bash").expect("the fence");
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            {
                let chat = view.active_chat_mut().expect("the session");
                chat.state.items.push(Item {
                    kind: ItemKind::AssistantText,
                    text: md.clone(),
                    tool: None,
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
                let ts =
                    cx.new(|cx| gpui_kit::component::text::TextViewState::markdown(&md, cx));
                chat.text_states.insert(0, ts);
            }
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(format!("copy-code-{fence_at}"), cx);
    })
    .unwrap();
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("the copy button left nothing in the clipboard");
    assert_eq!(
        copied.as_bytes(),
        command.as_bytes(),
        "the command was not copied byte for byte"
    );
}
