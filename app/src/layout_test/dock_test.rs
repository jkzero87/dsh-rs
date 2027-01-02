use super::*;

/// Window dock task STEP 2, dock-polish task STEP 1: the four status cells
/// live in the bottom dock and fill it edge to edge and down to the window's
/// bottom edge — no side margin, no gap below; each cell keeps its 18 px of
/// padding inside. The cells sit below the composer rows, inside the dock.
#[gpui_kit::test]
async fn footer_cells_span_the_dock_width(cx: &mut TestAppContext) {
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
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    let footer = get("footer");
    let dock = get("dock");
    let composer = get("composer");
    let speed = get("cell-speed");
    // New dock step 2/3: the dock is pinned to the window's bottom edge; the
    // SPEED cell stands at the right, as tall as the whole row — it reaches
    // the dock's right edge and bottom; the CONTEXT part reaches the dock's
    // bottom. Together the two parts span the dock's width: the CONTEXT cell
    // now reaches the dock's left edge (only the composer rows keep the 18 px
    // of side padding), the 1 px separator stands between the parts.
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;
    assert!(
        near(
            f32::from(speed.origin.x) + f32::from(speed.size.width),
            f32::from(dock.origin.x) + f32::from(dock.size.width)
        ),
        "SPEED does not reach the dock's right edge: {speed:?} vs dock {dock:?}"
    );
    assert!(
        near(
            f32::from(footer.origin.y) + f32::from(footer.size.height),
            f32::from(dock.origin.y) + f32::from(dock.size.height)
        ),
        "the CONTEXT part does not reach the dock's bottom edge: {footer:?} vs dock {dock:?}"
    );
    assert!(
        near(
            f32::from(speed.origin.y) + f32::from(speed.size.height),
            f32::from(dock.origin.y) + f32::from(dock.size.height)
        ),
        "SPEED does not reach the dock's bottom edge: {speed:?} vs dock {dock:?}"
    );
    assert!(
        near(
            f32::from(footer.origin.x),
            f32::from(dock.origin.x)
        ),
        "the CONTEXT part is not at the dock's left edge: {footer:?} vs dock {dock:?}"
    );
    assert!(
        near(
            f32::from(footer.origin.x) + f32::from(footer.size.width) + 1.,
            f32::from(speed.origin.x)
        ),
        "the parts do not span the dock's width: {footer:?} vs SPEED {speed:?}"
    );
    // The dock is pinned to the window's bottom edge, so the cells reach the
    // window's bottom edge too.
    assert!(
        near(
            f32::from(dock.origin.y) + f32::from(dock.size.height),
            H
        ),
        "the dock does not reach the window's bottom edge: {dock:?}"
    );
    // It stays inside the window and below the composer rows.
    assert!(
        footer.origin.x >= px(0.)
            && footer.origin.x + footer.size.width <= px(W)
            && footer.origin.y + footer.size.height <= px(H),
        "the footer is outside the {W}px window: {footer:?}"
    );
    assert!(
        footer.origin.y >= composer.origin.y + composer.size.height,
        "the footer is not below the composer rows: {footer:?} vs {composer:?}"
    );
}

/// New dock step 1/3, the 2026-12-26 design task: at 1700x800 the SPEED
/// cell stands at the right of the row — it starts at the top of the row
/// (under the 2 px top edge), ends at the bottom of the window and is
/// 420 px wide. The text row stays in the left column: neither the text
/// box nor the Send button reaches under the SPEED cell.
#[gpui_kit::test]
async fn speed_cell_stands_full_height_at_the_right(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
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
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;
    let dock = get("dock");
    let speed = get("cell-speed");
    let text_box = get("text-box");
    let send = get("send");
    // The SPEED cell starts at the top of the row: the dock's top edge is
    // the 2 px neon line, and the row starts right under it.
    assert!(
        near(
            f32::from(speed.origin.y),
            f32::from(dock.origin.y) + 2.
        ),
        "the SPEED cell does not start at the top of the row: {speed:?} vs dock {dock:?}"
    );
    // It ends at the bottom of the window — the dock is pinned to it.
    assert!(
        near(
            f32::from(speed.origin.y) + f32::from(speed.size.height),
            H
        ),
        "the SPEED cell does not end at the bottom of the window: {speed:?}"
    );
    // It is 420 px wide (the 2026-12-26 design task widened it from 400),
    // at the right edge of the dock.
    assert!(
        near(f32::from(speed.size.width), 420.),
        "the SPEED cell is not 420 px wide: {speed:?}"
    );
    assert!(
        near(
            f32::from(speed.origin.x) + f32::from(speed.size.width),
            f32::from(dock.origin.x) + f32::from(dock.size.width)
        ),
        "the SPEED cell is not at the dock's right edge: {speed:?} vs {dock:?}"
    );
    // The text row stays in the left column: neither the text box nor the
    // Send button reaches under the SPEED cell.
    assert!(
        f32::from(text_box.origin.x) + f32::from(text_box.size.width)
            <= f32::from(speed.origin.x),
        "the text box reaches under the SPEED cell: {text_box:?} vs {speed:?}"
    );
    assert!(
        f32::from(send.origin.x) + f32::from(send.size.width) <= f32::from(speed.origin.x),
        "the Send button reaches under the SPEED cell: {send:?} vs {speed:?}"
    );
}

/// New dock step 2/3: at 1700x800 the wide dock's SPEED cell draws the
/// gauge — a 200 x 200 box that lies fully inside the 420 px SPEED cell.
#[gpui_kit::test]
async fn the_gauge_is_200_square_and_inside_the_speed_cell(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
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
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;
    let gauge = get("speed-gauge");
    let speed = get("cell-speed");
    // The gauge is a 200 x 200 box.
    assert!(
        near(f32::from(gauge.size.width), 200.),
        "the gauge is not 200 px wide: {gauge:?}"
    );
    assert!(
        near(f32::from(gauge.size.height), 200.),
        "the gauge is not 200 px tall: {gauge:?}"
    );
    // It lies fully inside the SPEED cell.
    assert!(
        f32::from(gauge.origin.x) >= f32::from(speed.origin.x)
            && f32::from(gauge.origin.y) >= f32::from(speed.origin.y)
            && f32::from(gauge.origin.x) + f32::from(gauge.size.width)
                <= f32::from(speed.origin.x) + f32::from(speed.size.width)
            && f32::from(gauge.origin.y) + f32::from(gauge.size.height)
                <= f32::from(speed.origin.y) + f32::from(speed.size.height),
        "the gauge is not fully inside the SPEED cell: {gauge:?} vs {speed:?}"
    );
}

/// The 2026-12-26 task: the lamp and the phase time hang absolute in the
/// SPEED cell's corners and never touch the dial. The dial is the circle
/// inscribed in the gauge's box; this checks the closest point of each
/// corner element to the dial's centre stays at or beyond the radius. The
/// window is wide (the gauge row draws) and a turn runs with an engine
/// answer, so the bottom-left phase time draws too.
#[gpui_kit::test]
async fn the_lamp_and_the_time_do_not_touch_the_dial(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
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
            // A turn runs and the engine has answered, so the phase time
            // draws in the bottom left corner beside the lamp.
            if let Some(chat) = view.active_chat_mut() {
                chat.running = true;
            }
            view.pulse_answer = Some((
                crate::pulse::PulseAnswer {
                    running: true,
                    phase: "model".to_string(),
                    phase_ms: 8000,
                    detail: String::new(),
                    quiet_ms: 0,
                    worker_alive: true,
                },
                Instant::now(),
            ));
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
    // The dial: the circle inscribed in the gauge's box.
    let gauge = get("speed-gauge");
    let centre_x = f32::from(gauge.origin.x) + f32::from(gauge.size.width) / 2.;
    let centre_y = f32::from(gauge.origin.y) + f32::from(gauge.size.height) / 2.;
    let radius = f32::from(gauge.size.width).min(f32::from(gauge.size.height)) / 2.;
    // The closest point of a rect to the dial's centre must sit at or
    // beyond the radius, or the element touches the dial.
    let clears = |rect: Bounds<Pixels>, what: &str| {
        let left = f32::from(rect.origin.x);
        let right = f32::from(rect.origin.x) + f32::from(rect.size.width);
        let top = f32::from(rect.origin.y);
        let bottom = f32::from(rect.origin.y) + f32::from(rect.size.height);
        let near_x = centre_x.clamp(left, right);
        let near_y = centre_y.clamp(top, bottom);
        let dist = ((centre_x - near_x).powi(2) + (centre_y - near_y).powi(2)).sqrt();
        assert!(
            dist >= radius,
            "{what} touches the dial: {what} {rect:?}, dial centre ({centre_x}, {centre_y}), \
             radius {radius}, closest distance {dist}"
        );
    };
    clears(get("cell-speed-lamp"), "the lamp");
    clears(get("cell-speed-time"), "the phase time");
}

/// The 2026-12-26 task: the lamp's label in the wide dock's bottom left
/// corner does not overlap the dial — the circle inscribed in the gauge's
/// box. Two draws: the widest engine label ("ENGINE", a Dead lamp of a
/// running turn) and the failed label ("ERROR", the last turn ended with
/// an error). The size never shrinks below 10 px, and at both labels the
/// label's box clears the circle at its chosen size.
#[gpui_kit::test]
async fn the_label_does_not_overlap_the_dial(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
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
    // A turn runs and answered ten seconds ago: Dead(NoAnswer), label
    // "ENGINE" — the widest engine label.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| {
            if let Some(chat) = v.active_chat_mut() {
                chat.running = true;
            }
            v.pulse_answer = Some((
                crate::pulse::PulseAnswer {
                    running: true,
                    phase: "model".to_string(),
                    phase_ms: 8000,
                    detail: String::new(),
                    quiet_ms: 0,
                    worker_alive: true,
                },
                Instant::now() - Duration::from_secs(10),
            ));
        });
        window.render_frame(cx);
    })
    .unwrap();
    // The dial: the circle inscribed in the gauge's box. A label's box
    // clears the circle when the closest point of the box to the centre
    // sits at or beyond the radius.
    let clears = |rect: Bounds<Pixels>, gauge: Bounds<Pixels>, what: &str| {
        let centre_x = f32::from(gauge.origin.x) + f32::from(gauge.size.width) / 2.;
        let centre_y = f32::from(gauge.origin.y) + f32::from(gauge.size.height) / 2.;
        let radius = f32::from(gauge.size.width).min(f32::from(gauge.size.height)) / 2.;
        let left = f32::from(rect.origin.x);
        let right = f32::from(rect.origin.x) + f32::from(rect.size.width);
        let top = f32::from(rect.origin.y);
        let bottom = f32::from(rect.origin.y) + f32::from(rect.size.height);
        let near_x = centre_x.clamp(left, right);
        let near_y = centre_y.clamp(top, bottom);
        let dist = ((centre_x - near_x).powi(2) + (centre_y - near_y).powi(2)).sqrt();
        assert!(
            dist >= radius,
            "{what} touches the dial: {what} {rect:?}, dial centre ({centre_x}, {centre_y}), \
             radius {radius}, closest distance {dist}"
        );
    };
    let grab = |bounds: &std::collections::HashMap<String, Bounds<Pixels>>, name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    clears(
        {
            let bounds = capture.borrow();
            let label = grab(&bounds, "cell-speed-label");
            drop(bounds);
            label
        },
        {
            let bounds = capture.borrow();
            let gauge = grab(&bounds, "speed-gauge");
            drop(bounds);
            gauge
        },
        "the label",
    );
    // The failed turn: the last one ended with an error, the lamp Failed,
    // the label "ERROR" in the same corner.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| {
            if let Some(chat) = v.active_chat_mut() {
                chat.running = false;
                chat.state.last_turn_failed = true;
                let _ = chat.state.push_notice("error: boom".to_string());
            }
        });
        window.render_frame(cx);
    })
    .unwrap();
    clears(
        {
            let bounds = capture.borrow();
            let label = grab(&bounds, "cell-speed-label");
            drop(bounds);
            label
        },
        {
            let bounds = capture.borrow();
            let gauge = grab(&bounds, "speed-gauge");
            drop(bounds);
            gauge
        },
        "the failed label",
    );
}

/// The 2026-12-26 task: the column at the right of the wide dock's SPEED
/// cell keeps its height with the bars and with a three-line sentence —
/// the block of "last 30 steps" and its bars gives its place to the
/// sentence, and nothing else moves.
#[gpui_kit::test]
async fn the_column_keeps_its_height_with_the_bars_and_with_a_three_line_sentence(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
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
    // Idle: no label, the bars stand.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let col_with_bars = {
        let bounds = capture.borrow();
        bounds
            .get("cell-speed-col")
            .cloned()
            .expect("no bounds captured for `cell-speed-col`")
            .size
            .height
    };
    // The last turn ended with an error: Failed, the label, and a sentence
    // longer than three lines in the column.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| {
            if let Some(chat) = v.active_chat_mut() {
                chat.state.last_turn_failed = true;
                let _ = chat.state.push_notice(
                    "error: the engine said something very long indeed, and it goes past three \
                     lines of the column, so the sentence must cut the rest with an ellipsis"
                        .to_string(),
                );
            }
        });
        window.render_frame(cx);
    })
    .unwrap();
    let col_with_sentence = {
        let bounds = capture.borrow();
        bounds
            .get("cell-speed-col")
            .cloned()
            .expect("no bounds captured for `cell-speed-col`")
            .size
            .height
    };
    assert_eq!(
        col_with_bars, col_with_sentence,
        "the column changed height with the sentence: {} -> {}",
        f32::from(col_with_bars),
        f32::from(col_with_sentence)
    );
}

/// The 2026-12-30 task: a long error stays one line high in the wide dock
/// and inside its cell — the sentence the SPEED cell carries is one line
/// only, cut with an ellipsis at the column's width, and the dock and the
/// cell keep the height the bars' state gave them.
#[gpui_kit::test]
async fn a_long_error_stays_one_line_high_in_the_wide_dock_and_inside_its_cell(
    cx: &mut TestAppContext,
) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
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
    // Idle: no label, the bars stand. The frame also lands the column's
    // width — the budget the sentence is cut at.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let grab = |name: &str| -> Bounds<Pixels> {
        capture
            .borrow()
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    let dock_with_bars = f32::from(grab("dock").size.height);
    let speed_with_bars = f32::from(grab("cell-speed").size.height);
    // The last turn ended with a long error: Failed, the label, and the
    // sentence cut to one line in the column.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| {
            if let Some(chat) = v.active_chat_mut() {
                chat.state.last_turn_failed = true;
                let _ = chat.state.push_notice(
                    "error: the engine said something very long indeed, and it goes past one \
                     line of the column, so the sentence must cut the rest with an ellipsis"
                        .to_string(),
                );
            }
        });
        window.render_frame(cx);
    })
    .unwrap();
    // The dock and the cell keep their heights: the one-line sentence
    // moves nothing.
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;
    let dock_with_error = f32::from(grab("dock").size.height);
    assert!(
        near(dock_with_bars, dock_with_error),
        "the dock changed height with the long error: {} -> {}",
        dock_with_bars,
        dock_with_error
    );
    let speed_with_error = f32::from(grab("cell-speed").size.height);
    assert!(
        near(speed_with_bars, speed_with_error),
        "the speed cell changed height with the long error: {} -> {}",
        speed_with_bars,
        speed_with_error
    );
    // The sentence itself: one line high — its box is the text's own, one
    // 18 px line — where three lines would read 54.
    let sentence_text = f32::from(grab("cell-speed-sentence-text").size.height);
    assert!(
        near(sentence_text, 18.),
        "the long error's sentence is not one line high: {} px",
        sentence_text
    );
}

/// The 2026-12-26 task: Failed after an error, Idle after a stop and
/// after a normal end, Alive when the next turn starts. The events go
/// through the production pump — the same `session.status` and
/// `session.event` notifications the server sends.
#[gpui_kit::test]
async fn the_lamp_follows_failed_stop_and_the_next_turn(cx: &mut TestAppContext) {
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), probe());
            view.initialized = true;
            view
        })
    })
    .await;
    let active = cx.update(|app| {
        view.update(app, |v, _| {
            v.active.clone().expect("an active session")
        })
    });
    // A turn runs and ends with an error.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(status_notification(&active, "running"), cx);
            v.on_server_msg(
                event_notification(
                    &active,
                    serde_json::json!({
                        "type": "turn/end",
                        "seq": 1,
                        "time": "2026-12-26T00:00:00Z",
                        "data": {
                            "turn": 1,
                            "reason": { "kind": "error", "error": { "message": "boom", "code": "UNKNOWN" } }
                        }
                    }),
                ),
                cx,
            );
            v.on_server_msg(status_notification(&active, "idle"), cx);
        })
    });
    let state = cx.update(|app| view.update(app, |v, _| v.pulse_state()));
    assert_eq!(
        state,
        crate::pulse::LampState::Failed,
        "the lamp after a turn that ended with an error"
    );
    // The Failed sentence: the fixed prefix plus the first line of the
    // error — the transcript's own "error: boom" notice.
    let sentence = cx.update(|app| {
        view.update(app, |v, _| {
            let error = v.failed_error_line();
            crate::pulse::lamp_tooltip(
                &crate::pulse::LampState::Failed,
                None,
                None,
                error.as_deref(),
            )
        })
    });
    assert_eq!(
        sentence,
        "The task ended with an error: boom",
        "the Failed sentence"
    );
    // A stop: the turn ends aborted — Idle.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(
                event_notification(
                    &active,
                    serde_json::json!({
                        "type": "turn/end",
                        "seq": 2,
                        "time": "2026-12-26T00:00:01Z",
                        "data": { "turn": 2, "reason": { "kind": "aborted" } }
                    }),
                ),
                cx,
            );
            v.on_server_msg(status_notification(&active, "idle"), cx);
        })
    });
    let state = cx.update(|app| view.update(app, |v, _| v.pulse_state()));
    assert_eq!(state, crate::pulse::LampState::Idle, "the lamp after a stop");
    // A normal end — Idle.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(status_notification(&active, "running"), cx);
            v.on_server_msg(
                event_notification(
                    &active,
                    serde_json::json!({
                        "type": "turn/end",
                        "seq": 3,
                        "time": "2026-12-26T00:00:02Z",
                        "data": { "turn": 3, "reason": { "kind": "completed" } }
                    }),
                ),
                cx,
            );
            v.on_server_msg(status_notification(&active, "idle"), cx);
        })
    });
    let state = cx.update(|app| view.update(app, |v, _| v.pulse_state()));
    assert_eq!(
        state,
        crate::pulse::LampState::Idle,
        "the lamp after a normal end"
    );
    // The next turn starts — Alive.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(status_notification(&active, "running"), cx);
        })
    });
    let state = cx.update(|app| view.update(app, |v, _| v.pulse_state()));
    assert_eq!(
        state,
        crate::pulse::LampState::Alive,
        "the lamp when the next turn starts"
    );
}

/// The speed cell fix, the 2026-12-26 design task: at 1700x800 the SPEED
/// column's chart is 38 px tall, ends inside the SPEED cell, and the dock
/// is still 216 px — the column changed shape, it did not push the dock.
#[gpui_kit::test]
async fn the_speed_column_chart_is_38_and_the_dock_stays_216(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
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
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;
    // The chart: the `cell-speed-bar` wrapper inside the SPEED column.
    let bar = get("cell-speed-bar");
    assert!(
        near(f32::from(bar.size.height), 38.),
        "the column's chart is not 38 px tall: {bar:?}"
    );
    // It ends inside the SPEED cell.
    let speed = get("cell-speed");
    assert!(
        f32::from(bar.origin.y) + f32::from(bar.size.height)
            <= f32::from(speed.origin.y) + f32::from(speed.size.height) + 1.,
        "the chart does not end inside the SPEED cell: {bar:?} vs {speed:?}"
    );
    // The dock is still 216 px: the taller column did not push it.
    let dock = get("dock");
    assert!(
        near(f32::from(dock.size.height), 216.),
        "the dock is not 216 px tall: {dock:?}"
    );
}

/// The 2026-12-26 design task: the wide dock's SPEED column on centre
/// lines, at 1700x800. The name of "avg" — without the triangle, which is
/// absolute and never moves the word — and of "cache" share one centre x,
/// the middle of the left half; the two values share the middle of the
/// right half; SPEED, "last 30 steps" and the chart share the column's
/// centre x. The three blocks stand with equal gaps between them (the
/// column's `justify_between`), the two rows of 40 px touch with no gap,
/// the name's and the value's baselines stand on their rows' centre lines
/// (y=24.5 and y=32 from the row's top, placed with `text_baseline`),
/// "100%" fits inside its half, and the dock is still 216 px tall.
#[gpui_kit::test]
async fn the_speed_column_blocks_stand_on_their_centre_lines(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            // The cache at its full share: the value reads "100%".
            let state = view.active_state_mut().unwrap();
            state.cache_percent = Some(100);
            state.step_rates = vec![250];
            state.items.push(Item {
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
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;
    let centre_x = |b: &Bounds<Pixels>| f32::from(b.origin.x) + f32::from(b.size.width) / 2.;

    // The dock is still 216 px tall at 1700x800, and the column is 180 px
    // tall, centred in the row (the cell spans the whole row).
    let dock = get("dock");
    assert!(
        near(f32::from(dock.size.height), 216.),
        "the dock is not 216 px tall: {dock:?}"
    );
    let col = get("cell-speed-col");
    assert!(
        near(f32::from(col.size.height), 180.),
        "the column is not 180 px tall: {col:?}"
    );
    let speed = get("cell-speed");
    assert!(
        near(
            f32::from(col.origin.y) + f32::from(col.size.height) / 2.,
            f32::from(speed.origin.y) + f32::from(speed.size.height) / 2.
        ),
        "the column is not centred in the row: {col:?} vs {speed:?}"
    );

    // Block 1, 3: SPEED, "last 30 steps" and the chart share the column's
    // centre x.
    let title = get("cell-speed-title");
    let caption = get("cell-speed-caption");
    let bar = get("cell-speed-bar");
    assert!(
        near(f32::from(title.size.height), 24.),
        "the SPEED label is not 24 px tall: {title:?}"
    );
    assert!(
        near(centre_x(&title), centre_x(&col)),
        "SPEED is not centred in the column: {title:?} vs {col:?}"
    );
    assert!(
        near(centre_x(&caption), centre_x(&col)),
        "\"last 30 steps\" is not centred in the column: {caption:?} vs {col:?}"
    );
    assert!(
        near(centre_x(&bar), centre_x(&col)),
        "the chart is not as wide as the column: {bar:?} vs {col:?}"
    );
    assert!(
        near(f32::from(bar.size.height), 38.),
        "the chart is not 38 px tall: {bar:?}"
    );

    // Block 2: the two rows of 40 px touch with no gap; the gaps between
    // the three blocks are equal (the column's `justify_between`).
    let avg_row = get("cell-speed-avg-row");
    let cache_row = get("cell-speed-cache-row");
    assert!(
        near(f32::from(avg_row.size.height), 40.),
        "the avg row is not 40 px tall: {avg_row:?}"
    );
    assert!(
        near(f32::from(cache_row.size.height), 40.),
        "the cache row is not 40 px tall: {cache_row:?}"
    );
    assert!(
        near(
            f32::from(cache_row.origin.y),
            f32::from(avg_row.origin.y) + f32::from(avg_row.size.height)
        ),
        "the two rows do not touch with no gap: {avg_row:?} vs {cache_row:?}"
    );
    let gap_title_rows = f32::from(avg_row.origin.y)
        - (f32::from(title.origin.y) + f32::from(title.size.height));
    let gap_rows_caption = f32::from(caption.origin.y)
        - (f32::from(cache_row.origin.y) + f32::from(cache_row.size.height));
    assert!(
        near(gap_title_rows, gap_rows_caption),
        "the gaps between the three blocks are not equal: {gap_title_rows} vs {gap_rows_caption}"
    );

    // The names and the values on their halves' centres: the row is the
    // column's width, the two halves of 82 px stand centred in it, the
    // name centred in the left half, the value centred in the right half.
    let avg_name = get("cell-speed-avg-name");
    let cache_name = get("cell-speed-cache-name");
    let avg_value = get("cell-speed-avg-value");
    let cache_value = get("cell-speed-cache-value");
    let row_w = f32::from(avg_row.size.width);
    let slack = row_w - 164.;
    let left_mid = f32::from(avg_row.origin.x) + slack / 2. + 41.;
    let right_mid = left_mid + 82.;
    assert!(
        near(f32::from(avg_name.size.width), 82.),
        "the left half is not 82 px wide: {avg_name:?}"
    );
    assert!(
        near(centre_x(&avg_name), left_mid),
        "the avg name is not centred in the left half: {avg_name:?}, middle {left_mid}"
    );
    assert!(
        near(centre_x(&cache_name), left_mid),
        "the cache name is not centred in the left half: {cache_name:?}, middle {left_mid}"
    );
    assert!(
        near(centre_x(&avg_value), right_mid),
        "the avg value is not centred in the right half: {avg_value:?}, middle {right_mid}"
    );
    assert!(
        near(centre_x(&cache_value), right_mid),
        "the cache value is not centred in the right half: {cache_value:?}, middle {right_mid}"
    );

    // The baselines on the rows' centre lines: the middle of the small
    // letters of the name and the middle of the digits stand on y=20 —
    // the name's baseline at y=24.5 and the value's at y=32 from the row's
    // top, with [`crate::gauge::text_baseline`], as gauge.rs places the
    // rate. The offsets come from the window's own text system, the same
    // one the cell rendered with.
    cx.update_window(handle, |_, window, _| {
        let ts = window.text_system();
        let mut name_font = font(DOSSIS_FAMILY);
        name_font.weight = FontWeight::MEDIUM;
        let name_id = ts.resolve_font(&name_font);
        let mut value_font = font(DOSSIS_FAMILY);
        value_font.weight = FontWeight::BOLD;
        let value_id = ts.resolve_font(&value_font);
        let name_baseline = crate::gauge::text_baseline(
            f32::from(ts.ascent(name_id, px(20.))),
            f32::from(ts.descent(name_id, px(20.))),
            40.,
        );
        let value_baseline = crate::gauge::text_baseline(
            f32::from(ts.ascent(value_id, px(34.))),
            f32::from(ts.descent(value_id, px(34.))),
            40.,
        );
        for key in ["avg", "cache"] {
            let row = get(&format!("cell-speed-{key}-row"));
            let name = get(&format!("cell-speed-{key}-name"));
            let value = get(&format!("cell-speed-{key}-value"));
            assert!(
                near(
                    f32::from(name.origin.y) + name_baseline - f32::from(row.origin.y),
                    24.5
                ),
                "row {key}: the name's baseline is not at y=24.5: {name:?} vs {row:?}"
            );
            assert!(
                near(
                    f32::from(value.origin.y) + value_baseline - f32::from(row.origin.y),
                    32.0
                ),
                "row {key}: the value's baseline is not at y=32: {value:?} vs {row:?}"
            );
        }
        // "100%" fits inside its half: the text's width, measured with the
        // same font the cell rendered with, stays within 82 px.
        let mut text_w = 0.;
        for ch in "100%".chars() {
            let adv = ts
                .advance(value_id, px(34.), ch)
                .unwrap_or_else(|e| panic!("{e:?}"));
            text_w += f32::from(adv.width);
        }
        assert!(
            text_w <= 82.,
            "\"100%\" does not fit inside its 82 px half: {text_w}"
        );
    })
    .unwrap();
}

/// Dock-polish task STEP 1, dock cells task STEP 2, 2026-12-24 task, new
/// dock step 1/3: inside the dock at 1700 px, the SPEED cell reaches the
/// dock's right edge and the bottom of the row, the CONTEXT part reaches
/// the dock's bottom, each cell keeps its 18 px of padding inside, and each
/// cell's three rows keep their fixed heights, in order. Row 1 puts the
/// label at the left padding and the value at the right padding on one
/// baseline; the fixed-height bar row (16 px, the thin bars centred in it)
/// and the detail row (19 px) sit under it. The two cells no longer share
/// one row — the SPEED cell stands at the right, full height.
#[gpui_kit::test]
async fn dock_cells_reach_the_edges_and_share_their_rows(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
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
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    // The 2026-12-24 task: the TOKENS cell went away; the cells are
    // "context" and "speed".
    let cells = ["context", "speed"];
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;

    // New dock step 2/3: the CONTEXT cell's background reaches the dock's
    // left edge (only the composer rows keep the dock's 18 px of side
    // padding); the SPEED cell — now the gauge row — reaches the dock's
    // right edge. The two cells share the row: each reaches its bottom.
    let dock = get("dock");
    let first = get("cell-context");
    let last = get("cell-speed");
    assert!(
        near(
            f32::from(first.origin.x),
            f32::from(dock.origin.x)
        ),
        "the CONTEXT cell is not at the dock's left edge: {first:?} vs {dock:?}"
    );
    assert!(
        near(
            f32::from(last.origin.x) + f32::from(last.size.width),
            f32::from(dock.origin.x) + f32::from(dock.size.width)
        ),
        "the last cell does not reach the dock's right edge: {last:?} vs {dock:?}"
    );
    // Both cells reach the bottom of the row they share (the row's bottom is
    // the dock's bottom, pinned to the window's bottom edge).
    let row_bottom = {
        let footer = get("footer");
        f32::from(footer.origin.y) + f32::from(footer.size.height)
    };
    for cell in cells {
        let b = get(&format!("cell-{cell}"));
        assert!(
            near(
                f32::from(b.origin.y) + f32::from(b.size.height),
                row_bottom
            ),
            "cell {cell} does not reach the bottom edge: {b:?} vs row bottom {row_bottom}"
        );
    }

    // New dock step 2/3: only the CONTEXT cell keeps the three rows at their
    // fixed heights, in order — row 1, the bar row (16 px), the detail row
    // (19 px). The wide SPEED cell is the gauge row, without them; the
    // gauge-fits test covers its geometry.
    let cell = "context";
    let b = get(&format!("cell-{cell}"));
    // Dock cells task STEP 2: row 1 — the label starts at the cell's left
    // padding and the value ends at the cell's right padding.
    let label = get(&format!("cell-{cell}-label"));
    assert!(
        near(
            f32::from(label.origin.x) - f32::from(b.origin.x),
            f32::from(DOCK_CELL_PADDING)
        ),
        "cell {cell}: the label is not at the cell's left padding: {label:?} vs {b:?}"
    );
    let value = get(&format!("cell-{cell}-value"));
    assert!(
        near(
            f32::from(b.origin.x) + f32::from(b.size.width)
                - (f32::from(value.origin.x) + f32::from(value.size.width)),
            f32::from(DOCK_CELL_PADDING)
        ),
        "cell {cell}: the value does not end at the cell's right padding: {value:?} vs {b:?}"
    );
    let row1 = get(&format!("cell-{cell}-row1"));
    let bar = get(&format!("cell-{cell}-bar"));
    let detail = get(&format!("cell-{cell}-detail"));
    assert!(
        f32::from(row1.origin.y) + f32::from(row1.size.height) <= f32::from(bar.origin.y),
        "cell {cell}: the bar row is not under row 1: {row1:?} vs {bar:?}"
    );
    assert!(
        f32::from(bar.origin.y) + f32::from(bar.size.height) <= f32::from(detail.origin.y),
        "cell {cell}: the detail row is not under the bar row: {bar:?} vs {detail:?}"
    );
    assert!(
        near(
            f32::from(bar.size.height),
            f32::from(DOCK_BAR_ROW_H)
        ),
        "cell {cell}: the bar row is not the fixed height: {bar:?}"
    );
    assert!(
        near(
            f32::from(detail.size.height),
            f32::from(DOCK_CELL_ROW3_H)
        ),
        "cell {cell}: the detail row is not the fixed height: {detail:?}"
    );

    // Dock cells task STEP 2: the label and the value of row 1 sit on one
    // baseline — the label pushed down by the difference of the two fonts'
    // baseline offsets at the shared line height. The offsets come from the
    // window's own text system, the same one the cell rendered with.
    cx.update_window(handle, |_, window, _| {
        let ts = window.text_system();
        let mut label_font = font(MONO);
        label_font.weight = FontWeight::NORMAL;
        let mut value_font = font(DOSSIS_FAMILY);
        value_font.weight = FontWeight::MEDIUM;
        let drop_label = f32::from(ts.baseline_offset(
            ts.resolve_font(&label_font),
            DOCK_LABEL_SIZE,
            DOCK_CELL_ROW1_L,
        ));
        let drop_value = f32::from(ts.baseline_offset(
            ts.resolve_font(&value_font),
            DOCK_VALUE_SIZE,
            DOCK_CELL_ROW1_L,
        ));
        let label = get("cell-context-label");
        let value = get("cell-context-value");
        let label_baseline = f32::from(label.origin.y) + drop_label;
        let value_baseline = f32::from(value.origin.y) + drop_value;
        assert!(
            (label_baseline - value_baseline).abs() <= 0.5,
            "the label and the value are not on one baseline: {label_baseline} vs {value_baseline}"
        );
    })
    .unwrap();
}

/// Dock cells task STEP 2, 2026-12-24 task, new dock step 1/3: the two dock
/// cells keep their heights at three window widths (1700 px, 1300 px and
/// 1000 px — all wide docks). The rows' fixed heights do not depend on the
/// width: the CONTEXT cell keeps one height at every width, and the SPEED
/// cell is as tall as the whole row at every width.
#[gpui_kit::test]
async fn dock_cells_keep_equal_heights_at_three_widths(cx: &mut TestAppContext) {
    const H: f32 = 800.;
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;
    let mut context_at: Vec<(f32, f32)> = Vec::new(); // (width, cell height)
    for w in [1700., 1300., 1000.] {
        let capture = probe();
        let cap = capture.clone();
        let (_view, handle) = open_bare_view(cx, w, H, move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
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
        let get = |name: &str| -> Bounds<Pixels> {
            bounds
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("no bounds for `{name}` at {w} px"))
        };
        // New dock step 1/3: the SPEED cell stands at the right, full
        // height — as tall as the whole row under the 2 px top edge; the
        // CONTEXT cell keeps its fixed height. The two no longer share one
        // height at these wide docks.
        let dock = get("dock");
        let row_h = f32::from(dock.size.height) - 2.;
        let speed_h = f32::from(get("cell-speed").size.height);
        assert!(
            near(speed_h, row_h),
            "SPEED is not as tall as the whole row at {w} px: {speed_h} vs {row_h}"
        );
        context_at.push((w, f32::from(get("cell-context").size.height)));
    }
    // The fixed rows make the CONTEXT cell's height the same at every
    // width. The SPEED cell keeps the row's height at every width — checked
    // at each width above; the dock's own height can grow when the controls
    // row wraps, and SPEED is as tall as the whole row (new dock step 1/3).
    let (first_w, first_h) = context_at[0];
    for (w, h) in &context_at[1..] {
        assert!(
            (h - first_h).abs() <= 1.,
            "the CONTEXT cell height changes with the window width: {first_w} px at {first_h} vs {w} px at {h}"
        );
    }
}

/// Dock-polish task STEP 1: the SPEED chart — always 30 slots of equal
/// width, filled from the right, newest at the right edge; empty slots stay
/// empty. Zero samples draw no columns; two samples draw two thin columns at
/// the right edge, not two blocks; forty samples fill all 30 slots.
#[gpui_kit::test]
async fn speed_chart_slots_fill_from_the_right(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let cases: [(&str, Vec<u32>, usize); 3] = [
        ("none", Vec::new(), 0),
        ("two", vec![5, 9], 2),
        ("forty", (1..=40).collect(), 30),
    ];
    for (name, rates, expected) in cases {
        let capture = probe();
        let cap = capture.clone();
        let rates_case = rates.clone();
        let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                let state = view.active_state_mut().unwrap();
                state.items.push(Item {
                    kind: ItemKind::User,
                    text: "hola".into(),
                    tool: None,
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
                state.step_rates = rates_case;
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
        // The columns: one probe per filled slot, `cell-speed-col-{slot}`.
        let mut cols: Vec<(usize, Bounds<Pixels>)> = bounds
            .iter()
            .filter_map(|(key, b)| {
                key.strip_prefix("cell-speed-col-")
                    .and_then(|slot| slot.parse().ok())
                    .map(|slot| (slot, *b))
            })
            .collect();
        cols.sort_by_key(|(slot, _)| *slot);
        assert_eq!(
            cols.len(),
            expected,
            "case {name}: {} columns drawn, expected {expected}: {:?}",
            cols.len(),
            cols.iter().map(|(slot, _)| slot).collect::<Vec<_>>()
        );
        // The filled slots are the rightmost ones: with `expected` samples
        // the chart holds the last `expected` rates, newest at slot 29.
        let first_slot = 30 - expected;
        for (i, (slot, _)) in cols.iter().enumerate() {
            assert_eq!(
                *slot,
                first_slot + i,
                "case {name}: the filled slots are not the rightmost ones: {cols:?}"
            );
        }
        if expected == 0 {
            continue;
        }
        // Geometry: the bar row is the chart area; 30 equal slots fill it.
        let bar = bounds
            .get("cell-speed-bar")
            .cloned()
            .expect("the SPEED bar row");
        let slot_w = f32::from(bar.size.width) / 30.;
        let near = |a: f32, b: f32| (a - b).abs() <= 2.;
        for (slot, b) in &cols {
            let x = f32::from(b.origin.x) - f32::from(bar.origin.x);
            // The slot sits at its place among the 30, and the column fills
            // its slot — a thin column, not a block: its width is one slot
            // wide, never more.
            assert!(
                near(x, *slot as f32 * slot_w),
                "case {name}: slot {slot} is not at its place: x {x}, slot width {slot_w}"
            );
            assert!(
                f32::from(b.size.width) <= slot_w + 2.,
                "case {name}: slot {slot} draws a block, not a thin column: width {}",
                f32::from(b.size.width)
            );
        }
        // The newest sample sits at the right edge.
        let (_, newest) = cols.last().expect("the newest column");
        assert!(
            near(
                f32::from(newest.origin.x) + f32::from(newest.size.width),
                f32::from(bar.origin.x) + f32::from(bar.size.width)
            ),
            "case {name}: the newest column is not at the right edge: {newest:?} vs {bar:?}"
        );
    }
}

/// Dock-polish task STEP 1: the idle title-bar time — under one minute it
/// shows whole seconds ("8s"), never a dash when the session has a finished
/// turn. The TIME data left the strip for the title bar (`title_task`).
#[gpui_kit::test]
async fn idle_time_cell_shows_seconds_not_a_dash(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            // The session's row: one finished turn, 8 s of worked time.
            view.rows.push(SessionRow {
                id: "sess-worked".into(),
                label: "Session".into(),
                cwd: CWD.into(),
                updated: 0,
                running: false,
                waiting_approval: false,
                last_end: "completed".into(),
                worked_ms: 8_000,
                turns: 1,
                files_changed: None,
                added: None,
                removed: None,
                archived: false,
            });
            view.open_session("sess-worked", cx);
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
    let time_value = cx.update(|app| {
        let view = view.clone();
        view.update(app, |v, _| v.title_task().map(|task| task.time_value))
    });
    assert_eq!(
        time_value.as_deref(),
        Some("8s"),
        "the idle title-bar time does not show seconds: {time_value:?}"
    );
}

/// Dock-polish task STEP 1, dock cells task STEP 2, 2026-12-24 task: no text
/// may be cut or overlap at 1000 px. The window's font family (the embedded
/// Dosis and JetBrains Mono, registered like the theme does) renders the
/// longest strings the cells can show; at 1000 px the dock gives every cell
/// enough room for row 1 — CONTEXT's label, muted text and value, SPEED's
/// label and value — and row 3 — CONTEXT's widest legend item, SPEED's two
/// detail parts. The wide layout without the sidebar is the narrowest case:
/// the two cells share the 1000 px dock, and each cell is measured against
/// its own width.
#[gpui_kit::test]
async fn no_dock_text_is_cut_at_1000px(cx: &mut TestAppContext) {
    const W: f32 = 1000.;
    const H: f32 = 700.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            // The narrowest dock: no sidebar, the whole 1000 px for the dock.
            view.sidebar = false;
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
    // The 2026-12-24 task: each cell measured against its own width — the
    // cell minus its 18 px of padding on both sides.
    let content_of = |name: &str| -> f32 {
        let cell = bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"));
        let content = f32::from(cell.size.width) - 2. * f32::from(DOCK_CELL_PADDING);
        assert!(
            content > 0.,
            "the cell collapsed at 1000 px: {cell:?}"
        );
        content
    };
    let context = content_of("cell-context");
    let speed = content_of("cell-speed");

    // The platform text system with the embedded fonts, the same one the
    // theme registers at startup (theme.rs tests).
    let ts = TextSystem::new(gpui_kit::platform::current_platform(true).text_system());
    register_embedded_fonts(&ts).expect("the embedded fonts must register");
    let width = |family: &str, weight: FontWeight, size: Pixels, text: &str| -> f32 {
        let mut f = font(family);
        f.weight = weight;
        let id = ts.resolve_font(&f);
        let mut w = 0.;
        for ch in text.chars() {
            let adv = ts
                .advance(id, size, ch)
                .unwrap_or_else(|e| panic!("cannot measure {ch:?} in {family}: {e}"));
            w += f32::from(adv.width);
        }
        w
    };
    // The longest label, in the monospace family at the label size.
    let label = width(MONO, FontWeight::NORMAL, DOCK_LABEL_SIZE, "CONTEXT");
    assert!(
        label <= context,
        "the longest label is cut at 1000 px: {label} px of text in {context} px of cell"
    );

    // Dock cells task STEP 2 and the 2026-12-24 task: row 1 puts the label
    // at the left edge, the muted text right after it and the value at the
    // right on one line; row 3 the legend items (CONTEXT) or the detail in
    // two parts (SPEED). At 1000 px neither row may be cut nor overlap, so
    // each cell's texts (plus a few px of breathing room) must fit its own
    // content width.
    let gap = 6.;
    let label_at = |text: &str| width(MONO, FontWeight::NORMAL, DOCK_LABEL_SIZE, text);
    let value_at = |text: &str| width(DOSSIS_FAMILY, FontWeight::MEDIUM, DOCK_VALUE_SIZE, text);
    let detail_at = |text: &str| width(DOSSIS_FAMILY, FontWeight::MEDIUM, DOCK_DETAIL_SIZE, text);

    // Row 1 — CONTEXT: label + muted text + value; SPEED: label + value.
    // The longest muted text is the one with the summarize point.
    let context_row1 = label_at("CONTEXT")
        + detail_at("46K of 131K · 61K until it compacts")
        + value_at("100%");
    assert!(
        context_row1 + gap <= context,
        "cell context: the label, the muted text and the value are cut at 1000 px: \
         {context_row1} + {gap} gap in {context} px of cell"
    );
    let speed_row1 = label_at("SPEED") + value_at("1024 tok/s");
    assert!(
        speed_row1 + gap <= speed,
        "cell speed: the label and the value are cut at 1000 px: \
         {speed_row1} + {gap} gap in {speed} px of cell"
    );

    // Row 3 — CONTEXT: the widest legend item fits (the items that do not
    // fit disappear whole, but at least the widest one must show). The
    // item: the 8 px square, 6 px inside, the name, 6 px, the tokens — the
    // figures of the 1700 px test below.
    for (name, tokens) in [
        ("Files", "28K"),
        ("Thinking", "9K"),
        ("Actions", "3K"),
        ("You", "1K"),
        ("Rules", "5K"),
    ] {
        let item = 8. + 6. + detail_at(name) + 6. + detail_at(tokens);
        assert!(
            item <= context,
            "cell context: the legend item `{name} {tokens}` is cut at 1000 px: \
             {item} px in {context} px of cell"
        );
    }
    // Row 3 — SPEED: the detail-left + detail-right at the figures the cell
    // shows in their canonical form (2026-12-24 task): the average and the
    // cache share at the left, the tokens written at the right.
    let speed_row3 = detail_at("avg 1024 · cache 100%") + detail_at("1.1M written");
    assert!(
        speed_row3 + gap <= speed,
        "cell speed: the detail parts are cut at 1000 px: \
         {speed_row3} + {gap} gap in {speed} px of cell"
    );
    println!(
        "1000 px dock: context {context} px; speed {speed} px; label {label} px",
    );
}

/// Tool call time piece 3: the dock's word carries the running tool call's
/// own time — "tool 34 s" — at 1000 px: the word cell fits inside its
/// block, does not overlap the time at its right, and the whole string
/// draws — the word div is never cut.
#[gpui_kit::test]
async fn the_dock_word_with_the_tool_time_fits_at_1000px(cx: &mut TestAppContext) {
    const W: f32 = 1000.;
    const H: f32 = 700.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
                // A's running tool call started 34 s before now — the
                // word carries "34 s". The fixture's call time is 1970;
                // the real now would give an absurd word.
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let tool = state
                    .agent_step_mut(0)
                    .unwrap()
                    .inner
                    .items
                    .iter_mut()
                    .find_map(|item| item.tool.as_mut())
                    .expect("A's step carries the tool row");
                tool.started_at = Some(now_ms.saturating_sub(34_000));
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
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    let block = get("cell-speed-now-a-block");
    let word = get("cell-speed-now-a-word");
    let time = get("cell-speed-now-a-time");
    // The word inside its block, no overlap with the time at the right.
    assert!(
        f32::from(word.origin.x) >= f32::from(block.origin.x)
            && f32::from(word.origin.x) + f32::from(word.size.width)
                <= f32::from(block.origin.x) + f32::from(block.size.width),
        "the word is not inside its block: {word:?} vs {block:?}"
    );
    assert!(
        f32::from(word.origin.x) + f32::from(word.size.width)
            <= f32::from(time.origin.x) + 0.5,
        "the word overlaps its time: {word:?} vs {time:?}"
    );
    // No text cut: the word div draws the whole string, at least as wide
    // as the measured "tool 34 s" in the window's font.
    let ts = TextSystem::new(gpui_kit::platform::current_platform(true).text_system());
    register_embedded_fonts(&ts).expect("the embedded fonts must register");
    let mut f = font(DOSSIS_FAMILY);
    f.weight = FontWeight::MEDIUM;
    let id = ts.resolve_font(&f);
    let mut w = 0.;
    for ch in "tool 34 s".chars() {
        let adv = ts
            .advance(id, px(18.), ch)
            .unwrap_or_else(|e| panic!("cannot measure {ch:?}: {e}"));
        w += f32::from(adv.width);
    }
    assert!(
        f32::from(word.size.width) + 1. >= w,
        "the word cell cuts the text: {:.1} px of cell for {:.1} px of \"tool 34 s\"",
        f32::from(word.size.width),
        w
    );
    println!(
        "1000 px dock word: {} px of cell for \"tool 34 s\" ({} px measured)",
        f32::from(word.size.width),
        w
    );
}

/// The 2026-12-24 task, new dock step 1/3: the CONTEXT cell's stacked bar
/// at 1700 px — the engine's count of what fills the context (46K of 131K,
/// summarizing at 107520). The SPEED cell is the 400 px cell at the right
/// and the CONTEXT cell fills the left column; the segments touch each
/// other and add up to their share of the window; a part at zero tokens
/// (notes) draws no segment; and the amber mark sits at compact_at /
/// window of the bar.
#[gpui_kit::test]
async fn context_parts_bar_at_1700px(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            // The engine's count: 46K of 131K tokens, summarizing at 107520.
            let state = view.active_state_mut().unwrap();
            state.context_parts = Some(ContextParts {
                files: 28_000,
                thinking: 9_000,
                actions: 3_000,
                yours: 1_000,
                notes: 0,
                rules: 5_000,
                compact_at: 107_520,
                window: 131_072,
            });
            state.items.push(Item {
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
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };
    let near = |a: f32, b: f32| (a - b).abs() <= 3.;

    // New dock step 2/3, the 2026-12-26 design task: SPEED is the 420 px
    // cell at the right; the CONTEXT cell fills the left column — the dock
    // minus the SPEED cell and the 1 px separator. The cell reaches the
    // dock's left edge now (only the composer rows keep the 18 px of side
    // padding), so no side padding is subtracted.
    let context = get("cell-context");
    let speed = get("cell-speed");
    let context_w = f32::from(context.size.width);
    let speed_w = f32::from(speed.size.width);
    let dock = get("dock");
    assert!(
        near(speed_w, 420.),
        "SPEED is not the 420 px cell at the right: {speed_w}"
    );
    assert!(
        near(
            context_w,
            f32::from(dock.size.width) - speed_w - 1.
        ),
        "CONTEXT does not fill the left column: {context_w} of {} - {speed_w} - 1",
        f32::from(dock.size.width)
    );

    // The bar: the segments in the bar's order, touching, each as wide as
    // its tokens / window of the bar, adding up to 46000 / 131072 of it.
    let bar = get("cell-context-bar");
    let bar_w = f32::from(bar.size.width);
    let parts = [
        ("files", 28_000),
        ("thinking", 9_000),
        ("actions", 3_000),
        ("yours", 1_000),
        ("rules", 5_000),
    ];
    let mut sum = 0.;
    let mut prev_end: Option<f32> = None;
    for (name, tokens) in parts {
        let seg = get(&format!("cell-context-part-{name}"));
        let seg_w = f32::from(seg.size.width);
        let x = f32::from(seg.origin.x) - f32::from(bar.origin.x);
        if let Some(end) = prev_end {
            assert!(
                near(x, end),
                "the {name} segment does not touch the previous one: {x} vs {end}"
            );
        }
        prev_end = Some(x + seg_w);
        sum += seg_w;
        assert!(
            near(seg_w, tokens as f32 / 131_072. * bar_w),
            "the {name} segment is not its share of the window: {seg_w} px of {bar_w}"
        );
    }
    assert!(
        near(sum, 46_000. / 131_072. * bar_w),
        "the segments do not add up to their share of the window: {sum} px of {bar_w}"
    );
    // notes draws no segment.
    assert!(
        bounds.get("cell-context-part-notes").is_none(),
        "notes drew a segment at zero tokens"
    );
    // The amber mark sits at compact_at / window of the bar.
    let mark = get("cell-context-mark");
    let mark_x = f32::from(mark.origin.x) - f32::from(bar.origin.x);
    assert!(
        near(mark_x, 107_520. / 131_072. * bar_w),
        "the mark is not at the summarize point: {mark_x} px of {bar_w}"
    );
}

/// The 2026-12-24 context detail task, at 1700 px: closed (the default) the
/// `context-detail` probe does not exist — nothing looks different from
/// today. Open, the block ends exactly where the row of cells begins, its
/// two columns — the six kinds and the largest list — sit side by side with
/// their rows at one height (22 px each), the amber mark sits at
/// compact_at / window of the 72 px chart, and the dock still ends at the
/// window's bottom edge — the block pushes the transcript up, it does not
/// float over it.
#[gpui_kit::test]
async fn context_detail_at_1700px(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            // The engine's count: 46K of 131K tokens, summarizing at 107520.
            let state = view.active_state_mut().unwrap();
            state.context_parts = Some(ContextParts {
                files: 28_000,
                thinking: 9_000,
                actions: 3_000,
                yours: 1_000,
                notes: 0,
                rules: 5_000,
                compact_at: 107_520,
                window: 131_072,
            });
            // A few steps of history for the chart, the newest at the
            // right — the 2026-12-24 chart task: the parts of each step,
            // not its total. The newest step is the session's split; the
            // older ones carry less files.
            let step = |files: u64| ContextParts {
                files,
                thinking: 9_000,
                actions: 3_000,
                yours: 1_000,
                notes: 0,
                rules: 5_000,
                compact_at: 107_520,
                window: 131_072,
            };
            state.context_history =
                vec![step(4_000), step(12_000), step(24_000), step(28_000)];
            // The largest list: three entries, largest first — the detail
            // draws the two columns side by side.
            state.context_largest = vec![
                ("crates/dsh-agent/src/agent_loop.rs".to_string(), 14_000),
                ("cargo test --release -p dsh-agent".to_string(), 6_000),
                ("crates/dsh-agent/src/conversation.rs".to_string(), 3_000),
            ];
            state.items.push(Item {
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
    let redraw = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    };
    let near = |a: f32, b: f32| (a - b).abs() <= 3.;

    // Closed is the default: the detail block is not drawn at all.
    redraw(cx);
    assert!(
        capture.borrow().get("context-detail").is_none(),
        "the detail block is drawn while closed"
    );

    // A click on the CONTEXT cell opens it.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.context_detail_open = true;
            cx.notify();
        })
    });
    redraw(cx);
    let bounds = capture.borrow();
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };

    // The block ends exactly where the row of cells begins.
    let detail = get("context-detail");
    let context_cell = get("cell-context");
    assert!(
        near(
            f32::from(detail.origin.y) + f32::from(detail.size.height),
            f32::from(context_cell.origin.y)
        ),
        "the detail block does not end at the row of cells: {detail:?} vs {context_cell:?}"
    );

    // The six rows share one height — 22 px each, all six shown, also at 0.
    for key in ["files", "thinking", "actions", "yours", "notes", "rules"] {
        let row = get(&format!("context-detail-row-{key}"));
        assert!(
            (f32::from(row.size.height) - 22.).abs() <= 1.,
            "the {key} row is not 22 px high: {row:?}"
        );
    }

    // The two columns side by side (the 2026-12-24 task): the kinds on the
    // left, the largest on the right. The columns do not overlap, row n of
    // the list has the same height on screen as row n of the kinds, and
    // every percent of the left column ends at the same x.
    let kinds = ["files", "thinking", "actions", "yours", "notes", "rules"];
    let kind_rows: Vec<_> = kinds
        .iter()
        .map(|key| get(&format!("context-detail-row-{key}")))
        .collect();
    let largest_rows: Vec<_> = (0..3)
        .map(|n| get(&format!("context-detail-largest-row-{n}")))
        .collect();
    for (n, left) in kind_rows.iter().enumerate() {
        for right in &largest_rows {
            assert!(
                f32::from(left.origin.x) + f32::from(left.size.width)
                    <= f32::from(right.origin.x) + 1.,
                "the two columns overlap at row {n}: {:?} vs {:?}",
                left,
                right
            );
        }
    }
    for (n, (left, right)) in kind_rows.iter().zip(largest_rows.iter()).enumerate() {
        assert!(
            (f32::from(right.size.height) - f32::from(left.size.height)).abs() <= 1.,
            "row {n} of the two columns differ in height: {:?} vs {:?}",
            left,
            right
        );
    }
    let mut percent_end = None;
    for key in kinds {
        let row = get(&format!("context-detail-row-{key}"));
        let percent = get(&format!("context-detail-percent-{key}"));
        let end = f32::from(percent.origin.x) + f32::from(percent.size.width);
        assert!(
            end <= f32::from(row.origin.x) + f32::from(row.size.width) + 1.,
            "the {key} percent leaves its row: {end} vs {:?}",
            row
        );
        match percent_end {
            None => percent_end = Some(end),
            Some(first) => assert!(
                (end - first).abs() <= 1.,
                "the percents do not end at the same x: {end} vs {first}"
            ),
        }
    }

    // The amber mark sits at compact_at / window of the 72 px chart, from
    // the bottom.
    let chart = get("context-detail-chart");
    let chart_h = f32::from(chart.size.height);
    assert!(near(chart_h, 72.), "the chart is not 72 px high: {chart_h}");
    let mark = get("context-detail-mark");
    let mark_from_bottom = f32::from(chart.origin.y)
        + chart_h
        - (f32::from(mark.origin.y) + f32::from(mark.size.height));
    assert!(
        near(mark_from_bottom, 107_520. / 131_072. * 72.),
        "the mark is not at the summarize point of the chart: {mark_from_bottom} px of {chart_h}"
    );

    // The 2026-12-24 visual fix: the legend row's texts are not taller
    // than the row — the 15 px texts carry the row's line height, so the
    // "g" of "Thinking" keeps its tail. Each legend item is probed as
    // `cell-context-legend-item-{key}`; notes, at zero tokens, draws no
    // item.
    let legend_row = get("cell-context-detail");
    let row_h = f32::from(legend_row.size.height);
    for key in ["files", "thinking", "actions", "yours", "rules"] {
        let item = get(&format!("cell-context-legend-item-{key}"));
        assert!(
            f32::from(item.size.height) <= row_h + 1.,
            "the {key} legend item is taller than the row: {:?} vs {:?}",
            item,
            legend_row
        );
    }

    // The dock still ends at the window's bottom edge: the block pushed the
    // transcript up, it did not float over it.
    let dock = get("dock");
    assert!(
        near(f32::from(dock.origin.y) + f32::from(dock.size.height), H),
        "the dock does not end at the window's bottom edge: {dock:?}"
    );
}

/// The open context detail must not push the cells out of a short window:
/// 1364x560 with the detail open, the row of cells ends inside the window.
/// The detail block carries a maximum height with vertical scroll inside it,
/// so the cells keep their place at the window's bottom edge.
#[gpui_kit::test]
async fn the_open_detail_keeps_the_cells_inside_a_short_window(cx: &mut TestAppContext) {
    const W: f32 = 1364.;
    const H: f32 = 560.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            // The engine's count: 46K of 131K tokens, compacts at 107520.
            let state = view.active_state_mut().unwrap();
            state.context_parts = Some(ContextParts {
                files: 28_000,
                thinking: 9_000,
                actions: 3_000,
                yours: 1_000,
                notes: 0,
                rules: 5_000,
                compact_at: 107_520,
                window: 131_072,
            });
            let step = |files: u64| ContextParts {
                files,
                thinking: 9_000,
                actions: 3_000,
                yours: 1_000,
                notes: 0,
                rules: 5_000,
                compact_at: 107_520,
                window: 131_072,
            };
            state.context_history =
                vec![step(4_000), step(12_000), step(24_000), step(28_000)];
            state.context_largest = vec![
                ("crates/dsh-agent/src/agent_loop.rs".to_string(), 14_000),
                ("cargo test --release -p dsh-agent".to_string(), 6_000),
                ("crates/dsh-agent/src/conversation.rs".to_string(), 3_000),
            ];
            state.items.push(Item {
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

    // A click on the CONTEXT cell opens the detail.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.context_detail_open = true;
            cx.notify();
        })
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
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };

    // The detail block is drawn.
    assert!(
        bounds.get("context-detail").is_some(),
        "the detail block was not drawn"
    );
    // The row of cells ends inside the window: the detail block does not
    // push the cells past the bottom edge.
    for cell in ["cell-context", "cell-speed"] {
        let b = get(cell);
        let bottom = f32::from(b.origin.y) + f32::from(b.size.height);
        assert!(
            bottom <= H + 0.5,
            "the {cell} cell ends outside the {H} px window: bottom at {bottom} px ({b:?})"
        );
    }
}

/// Window dock task STEP 2: the bottom dock is static — it spans from the
/// sidebar's right edge (or the window's left edge when the sidebar is
/// hidden) to the window's right edge, pinned to the window's bottom edge,
/// and the transcript ends exactly at its top edge. Dragging the reading
/// width (changing its preference and redrawing) must not move or resize
/// it. Three window sizes, two reading widths, plus the hidden sidebar.
#[gpui_kit::test]
async fn dock_is_static_at_the_bottom_of_the_chat_area(cx: &mut TestAppContext) {
    for (w, h) in [(760., 600.), (WIDTH, HEIGHT), (1700., 800.)] {
        for pref in [Some(640.), Some(900.)] {
            let capture = probe();
            let cap = capture.clone();
            let (view, handle) = open_bare_view(cx, w, h, move |window, cx| {
                cx.new(|cx| {
                    let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                    view.reading_width_pref = pref;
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
            let redraw = |cx: &mut TestAppContext| {
                cx.update_window(handle, |_, window, cx| {
                    window.render_frame(cx);
                })
                .unwrap();
            };
            let bounds = |cx: &mut TestAppContext| {
                cx.update(|app| {
                    view.update(app, |v, _| v.bounds_probe.borrow().clone())
                })
            };
            redraw(cx);
            let b = bounds(cx);
            let get = |name: &str| -> Bounds<Pixels> {
                b.get(name)
                    .cloned()
                    .unwrap_or_else(|| panic!("no bounds for `{name}` at {w}x{h} {pref:?}"))
            };
            let dock = get("dock");
            let sidebar = get("sidebar");
            let transcript = get("transcript");
            let column = get("chat-column");

            // The dock spans the chat area: from the sidebar's right edge
            // to the window's right edge, pinned to the window's bottom.
            let sidebar_right = sidebar.origin.x + sidebar.size.width;
            assert!(
                (f32::from(dock.origin.x) - f32::from(sidebar_right)).abs() <= 1.,
                "the dock does not start at the sidebar's right edge at {w}x{h} {pref:?}: {dock:?} vs sidebar {sidebar:?}"
            );
            assert!(
                (f32::from(dock.origin.x) + f32::from(dock.size.width) - w).abs() <= 1.,
                "the dock does not reach the window's right edge at {w}x{h} {pref:?}: {dock:?}"
            );
            assert!(
                (f32::from(dock.origin.y) + f32::from(dock.size.height) - h).abs() <= 1.,
                "the dock is not at the window's bottom edge at {w}x{h} {pref:?}: {dock:?}"
            );
            assert!(
                (f32::from(dock.size.width) - f32::from(column.size.width)).abs() <= 1.,
                "the dock does not span the chat column at {w}x{h} {pref:?}: {dock:?} vs {column:?}"
            );
            // The transcript ends exactly at the dock's top edge.
            assert!(
                (f32::from(transcript.origin.y)
                    + f32::from(transcript.size.height)
                    - f32::from(dock.origin.y))
                    .abs() <= 2.,
                "the transcript does not end at the dock's top edge at {w}x{h} {pref:?}: {transcript:?} vs {dock:?}"
            );

            // The reading width drag: the preference changes (what a drag
            // does), a redraw follows — the dock must not move or resize.
            let other = if pref == Some(640.) { Some(900.) } else { Some(640.) };
            cx.update(|app| {
                view.update(app, |v, cx| {
                    v.reading_width_pref = other;
                    cx.notify();
                })
            });
            redraw(cx);
            let dock_after = bounds(cx)
                .get("dock")
                .cloned()
                .expect("the dock after the width drag");
            assert!(
                (f32::from(dock_after.origin.x) - f32::from(dock.origin.x)).abs() <= 1.
                    && (f32::from(dock_after.origin.y) - f32::from(dock.origin.y)).abs() <= 1.
                    && (f32::from(dock_after.size.width) - f32::from(dock.size.width)).abs()
                        <= 1.
                    && (f32::from(dock_after.size.height) - f32::from(dock.size.height)).abs()
                        <= 1.,
                "the width drag moved the dock at {w}x{h} {pref:?}: {dock:?} -> {dock_after:?}"
            );
        }
    }

    // The hidden sidebar: the dock starts at the window's left edge.
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view.sidebar = false;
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
    let b = capture.borrow();
    let dock = b.get("dock").cloned().expect("the dock without the sidebar");
    assert!(
        f32::from(dock.origin.x) <= 1.,
        "the dock does not start at the window's left edge without the sidebar: {dock:?}"
    );
    assert!(
        (f32::from(dock.origin.x) + f32::from(dock.size.width) - WIDTH).abs() <= 1.,
        "the dock does not reach the window's right edge without the sidebar: {dock:?}"
    );
}

/// The 2026-12-26 task: the needle lands on the gauge's bounds — the
/// sibling reads the `"speed-gauge"` bounds from the probe map in its
/// canvas prepaint callback. Also after a resize and with the sidebar
/// hidden, when the gauge moves.
#[gpui_kit::test]
async fn the_needle_lands_on_the_gauges_bounds(cx: &mut TestAppContext) {
    let (view, _needle, handle) = open_shell_view(cx, 1700., 800.).await;
    let capture = view_probe(&view, cx);

    // The first frame: ChatView's gauge writes its bounds, the sibling
    // reads them and marks where it sat.
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    let gauge = capture.borrow().get("speed-gauge").cloned();
    let placed = capture.borrow().get("needle").cloned();
    assert!(gauge.is_some(), "the gauge drew no bounds");
    assert_eq!(
        placed, gauge,
        "the needle did not land on the gauge's bounds"
    );

    // A resize: the dock narrows, the gauge moves; the needle follows on
    // the next frame — the chat re-renders because its bounds changed.
    cx.update_window(handle, |_, window, _| {
        window.resize(size(px(1200.), px(800.)));
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    let gauge = capture.borrow().get("speed-gauge").cloned();
    let placed = capture.borrow().get("needle").cloned();
    assert_eq!(placed, gauge, "after a resize the needle left the gauge");

    // The sidebar hidden: the chat column widens, the gauge moves; the
    // needle follows.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.sidebar = false;
            cx.notify();
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    let gauge = capture.borrow().get("speed-gauge").cloned();
    let placed = capture.borrow().get("needle").cloned();
    assert_eq!(placed, gauge, "with the sidebar hidden the needle left the gauge");
}

/// The needle's own markers carry the real bounds of the elements that
/// draw them — written in their prepaints, not by hand from the gauge's
/// bounds — so a frame that paints them at the wrong place shows it: at
/// 1700x800 with two cards, "needle" has the gauge's origin and
/// "needle-yinyang" the title-bar cell's, both in window coordinates.
#[gpui_kit::test]
async fn the_needle_and_symbol_markers_land_on_their_cells(cx: &mut TestAppContext) {
    let (view, _needle, handle) = open_shell_view(cx, 1700., 800.).await;
    let capture = view_probe(&view, cx);

    // Two cards: the title bar's two GPU cells become the yin-yang cell,
    // and the sibling draws the symbol over it.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.title_status = Some(crate::title_status::TitleStatus {
                git: None,
                gpus: vec![
                    crate::title_status::GpuCard {
                        used_mb: 8_192,
                        total_mb: 16_384,
                        temp_c: 52,
                    },
                    crate::title_status::GpuCard {
                        used_mb: 4_096,
                        total_mb: 16_384,
                        temp_c: 61,
                    },
                ],
                model: crate::title_status::ModelState::Off,
                separate: false,
            });
            cx.notify();
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();

    let bounds = capture.borrow();
    let gauge = bounds
        .get("speed-gauge")
        .cloned()
        .expect("no speed-gauge bounds");
    let needle = bounds.get("needle").cloned().expect("no needle marker");
    assert_eq!(
        needle.origin, gauge.origin,
        "the needle marker is not at the gauge's origin: needle {needle:?}, gauge {gauge:?}"
    );
    let cell = bounds
        .get("gpu-yinyang")
        .cloned()
        .expect("no gpu-yinyang bounds");
    let symbol = bounds
        .get("needle-yinyang")
        .cloned()
        .expect("no needle-yinyang marker");
    assert_eq!(
        symbol.origin, cell.origin,
        "the symbol marker is not at the cell's origin: symbol {symbol:?}, cell {cell:?}"
    );
}

/// The 2026-12-26 task: `needle_on_top()` is false in each overlap case —
/// the settings panel, the row tooltip, the context detail, the file panel
/// and the `@`/`/` popup — and the gauge is then complete: ChatView draws
/// the needle, the number and the cap itself. The component menus anchor
/// to their buttons, away from the dock's right edge where the gauge
/// stands, and the app has no dialogs; neither can reach the gauge.
///
/// Every case changes the state and notifies in one update: in test mode
/// that draws the window at once, and the explicit draw below is the frame
/// the assertions read.
#[gpui_kit::test]
async fn needle_on_top_is_false_when_something_covers_the_gauge(cx: &mut TestAppContext) {
    let (view, _needle, handle) = open_shell_view(cx, 1700., 800.).await;
    let capture = view_probe(&view, cx);

    // One frame: on top, the gauge complete without the needle layers.
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the wide dock's gauge with nothing over it must be on top"
    );
    assert!(capture.borrow().contains_key("needle"), "the sibling drew no marker");
    assert!(
        !capture.borrow().contains_key("gauge-needle"),
        "the gauge drew the needle layers while the sibling is on top"
    );

    // The settings panel over the chat column.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.settings_open = true;
            cx.notify();
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        !cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the settings panel must take the needle off the top"
    );
    assert!(
        capture.borrow().contains_key("gauge-needle"),
        "with the settings open the gauge must be complete"
    );
    assert!(
        !capture.borrow().contains_key("needle"),
        "with the settings open the sibling must draw nothing"
    );

    // The row tooltip beside the sidebar, the settings closed in the same
    // change: one notify draws both.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.settings_open = false;
            v.row_tooltip = Some(RowTooltip {
                id: "session-0".into(),
                label: "Session 0".into(),
                path: "/tmp/dsh-layout-test".into(),
                turns: 1,
                worked_ms: 0,
                clock: "17:47".into(),
                files_changed: None,
                added: None,
                removed: None,
            });
            cx.notify();
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        !cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the row tooltip must take the needle off the top"
    );
    assert!(
        capture.borrow().contains_key("gauge-needle"),
        "with the tooltip up the gauge must be complete"
    );
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.row_tooltip = None;
            cx.notify();
        })
    });

    // The context detail block inside the dock.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.context_detail_open = true;
            cx.notify();
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        !cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the context detail must take the needle off the top"
    );
    assert!(
        capture.borrow().contains_key("gauge-needle"),
        "with the detail open the gauge must be complete"
    );
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.context_detail_open = false;
            cx.notify();
        })
    });

    // The file panel beside the chat.
    std::fs::create_dir_all(CWD).expect("create the test dir");
    let file = format!("{CWD}/needle-overlap-panel.txt");
    std::fs::write(&file, "one line\n").expect("write the file-panel fixture");
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.open_file(file.clone(), 0, None, cx);
            cx.notify();
        })
    });
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        !cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the file panel must take the needle off the top"
    );
    assert!(
        capture.borrow().contains_key("gauge-needle"),
        "with the panel open the gauge must be complete"
    );
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.file_panel = None;
            cx.notify();
        })
    });

    // The `@`/`/` popup over the composer.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.popup.kind = Some(crate::popup::PopupKind::Commands);
            cx.notify();
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        !cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the popup must take the needle off the top"
    );
    assert!(
        capture.borrow().contains_key("gauge-needle"),
        "with the popup up the gauge must be complete"
    );

    // Every case closed again: on top, and the sibling draws.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.popup.close();
            cx.notify();
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the needle must be back on top with nothing over the gauge"
    );
    assert!(
        capture.borrow().contains_key("needle"),
        "the sibling must draw again with nothing over the gauge"
    );
    assert!(
        !capture.borrow().contains_key("gauge-needle"),
        "the gauge must not draw the needle layers again"
    );
}

/// The 2026-12-26 task: the probe map the shell's chat and needle share —
/// read from the chat's own field, so the test and the app read the same
/// map.
fn view_probe(
    view: &Entity<ChatView>,
    cx: &mut TestAppContext,
) -> Probe {
    cx.update(|app| view.read(app).bounds_probe.clone())
}

/// Controls on one row (task): the narrowest dock with the file panel
/// open — the sidebar at its floor, the panel at its 360 px floor, the
/// dock at its 688 px floor — with a long folder name and a long model
/// name: the row stays on one line, every control inside the card and
/// none overlapping; the folder name shrinks first and the model name
/// after, both ending with "…" rather than a control being cut.
#[gpui_kit::test]
async fn the_controls_row_stays_one_row_with_long_names_at_the_narrowest_dock(
    cx: &mut TestAppContext,
) {
    // The narrowest window that draws the dock beside the file panel:
    // the sidebar at its 240 px floor and the room at 1048 px, so the
    // panel takes 360 px and the dock the 688 px floor.
    const W: f32 = 1288.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.sidebar_width_pref = Some(crate::theme::SIDEBAR_WIDTH_MIN);
            // The session with messages: the dock draws.
            let id = view.active.clone().expect("an active session");
            if let Some(chat) = view.sessions.get_mut(&id) {
                // The long folder name: the folder control shows the
                // folder's base name.
                chat.folder = Some(format!(
                    "{CWD}/{}",
                    "folder-name-segment-".repeat(6)
                ));
            }
            // The long model name: no second dash, so the short name is
            // the whole name; the engine joins it.
            view.title_status = Some(crate::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: crate::title_status::ModelState::Up {
                    model: "verylongmodelnamewithoutdashes".to_string(),
                    engine: "Rust 0.12.0".to_string(),
                    model_file: None,
                    cards: None,
                    context: None,
                },
                separate: false,
            });
            view
        })
    })
    .await;
    // One user message moves the session to the dock card.
    cx.update(|app| {
        view.update(app, |v, _| {
            let state = v.active_state_mut().expect("the session");
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": "hello" } ] }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/end", "seq": 3, "time": "2026-12-25T00:00:00Z",
                "data": {}
            })));
        })
    });
    // The file panel open: the dock narrows to its floor.
    std::fs::create_dir_all(CWD).expect("create the test dir");
    let file = format!("{CWD}/controls-row-one-line.txt");
    std::fs::write(&file, "one line\n").expect("write the file-panel fixture");
    cx.update_window(handle, |_, _window, cx| {
        view.update(cx, |v, cx| v.open_file(file, 0, None, cx));
    })
    .unwrap();
    // Two frames: the first draws the names full (the row's width probe
    // lands), the second applies the budget to the narrowed dock.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.file_panel.is_some())),
        "open_file did not open the file panel"
    );
    cx.update_window(handle, |_, window, _| {
        let controls = [
            "attach-files",
            "folder-control",
            "effort-control",
            "permission-control",
            "agents-control",
            "model-control",
        ];
        let bounds: Vec<(String, Bounds<Pixels>)> = controls
            .iter()
            .map(|name| (name.to_string(), window.find(*name).bounds()))
            .collect();
        // All on one row: the same vertical place.
        let row_y = bounds[0].1.origin.y;
        for (name, b) in &bounds {
            assert!(
                (f32::from(b.origin.y) - f32::from(row_y)).abs() <= 0.5,
                "the {name} control left the row: {b:?}, the row sits at y {}",
                f32::from(row_y)
            );
        }
        // Inside the card.
        let card = capture
            .borrow()
            .get("composer")
            .cloned()
            .expect("the dock card drew no bounds");
        for (name, b) in &bounds {
            assert_bounds_inside(name, *b, card);
        }
        // None overlapping: sorted left to right, each ends before the
        // next begins.
        let mut sorted = bounds.clone();
        sorted.sort_by_key(|(_, b)| b.origin.x);
        for pair in sorted.windows(2) {
            let (left_name, left) = &pair[0];
            let (right_name, right) = &pair[1];
            assert!(
                f32::from(left.origin.x) + f32::from(left.size.width)
                    <= f32::from(right.origin.x) + 0.5,
                "the {left_name} control overlaps the {right_name} control: \
                 {left:?} beside {right:?}"
            );
        }
        // Both names shrank: each chip is narrower than its full text
        // plus its chrome — the folder's 20 px of padding (the dock's
        // folder is a plain label, no caret) and the model's 44 px plus
        // the 24 px LED.
        let style = window.text_style();
        let shaped = |text: &str| -> f32 {
            let run = crate::TextRun {
                len: text.len(),
                font: style.font(),
                color: Hsla::transparent_black(),
                ..Default::default()
            };
            f32::from(
                window
                    .text_system()
                    .layout_line(text, px(15.), &[run], None)
                    .width,
            )
        };
        let get = |name: &str| -> f32 {
            bounds
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, b)| f32::from(b.size.width))
                .expect("the control drew no bounds")
        };
        let folder_full = shaped(&folder_name(&format!(
            "{CWD}/{}",
            "folder-name-segment-".repeat(6)
        ))) + 20.;
        let model_full = shaped("verylongmodelnamewithoutdashes · Rust 0.12.0") + 44. + 24.;
        assert!(
            get("folder-control") < folder_full,
            "the folder name did not shrink: chip {} px, full {folder_full} px",
            get("folder-control")
        );
        assert!(
            get("model-control") < model_full,
            "the model name did not shrink: chip {} px, full {model_full} px",
            get("model-control")
        );
    })
    .unwrap();
}

/// Controls on one row (fix 1): the folder label of a session with
/// messages is a plain div carrying 10 px of padding each side — the
/// budget's limit must sit on its text only, as in the button. At the
/// narrowest dock with the file panel open the budget bottoms out at
/// the ellipsis: the label's text keeps that full width (the "…"
/// shows) and the chip is the limit plus the 20 px of padding, not
/// the limit itself — with the limit on the padded div the text would
/// lose 20 px and show nothing of it.
#[gpui_kit::test]
async fn the_folder_label_keeps_its_text_width_at_the_limited_width(
    cx: &mut TestAppContext,
) {
    // The same window as `the_controls_row_stays_one_row_with_long_names_at_the_narrowest_dock`:
    // the narrowest dock (688 px) with the file panel open.
    const W: f32 = 1288.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.sidebar_width_pref = Some(crate::theme::SIDEBAR_WIDTH_MIN);
            // The session with messages: the dock draws and the folder
            // control is the plain label (the fix's branch).
            let id = view.active.clone().expect("an active session");
            if let Some(chat) = view.sessions.get_mut(&id) {
                chat.folder = Some(format!("{CWD}/{}", "folder-name-segment-".repeat(6)));
            }
            // The long model name: with the long folder name the
            // budget bottoms out at the ellipsis for the folder.
            view.title_status = Some(crate::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: crate::title_status::ModelState::Up {
                    model: "verylongmodelnamewithoutdashes".to_string(),
                    engine: "Rust 0.12.0".to_string(),
                    model_file: None,
                    cards: None,
                    context: None,
                },
                separate: false,
            });
            view
        })
    })
    .await;
    // One user message moves the session to the dock card.
    cx.update(|app| {
        view.update(app, |v, _| {
            let state = v.active_state_mut().expect("the session");
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": "hello" } ] }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/end", "seq": 3, "time": "2026-12-25T00:00:00Z",
                "data": {}
            })));
        })
    });
    // The file panel open: the dock narrows to its floor.
    std::fs::create_dir_all(CWD).expect("create the test dir");
    let file = format!("{CWD}/folder-label-limit.txt");
    std::fs::write(&file, "one line\n").expect("write the file-panel fixture");
    cx.update_window(handle, |_, _window, cx| {
        view.update(cx, |v, cx| v.open_file(file, 0, None, cx));
    })
    .unwrap();
    // Two frames: the first draws the names full (the row's width
    // probe lands), the second applies the budget to the narrowed
    // dock.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.update_window(handle, |_, window, _| {
        let chip = f32::from(window.find("folder-control").bounds().size.width);
        let style = window.text_style();
        let run = crate::TextRun {
            len: "…".len(),
            font: style.font(),
            color: Hsla::transparent_black(),
            ..Default::default()
        };
        let ellipsis = f32::from(
            window
                .text_system()
                .layout_line("…", px(15.), &[run], None)
                .width,
        );
        // The text keeps the full limit: the chip is the ellipsis (the
        // budget's floor) plus the 20 px of padding each side.
        assert!(
            (chip - (ellipsis + 20.)).abs() <= 0.5,
            "the folder label's text lost the limit: chip {chip} px, \
             the limit is {ellipsis} px (the ellipsis) + 20 px of padding"
        );
    })
    .unwrap();
}

/// Controls on one row (fix 2): the budget reads the row's last frame
/// width. A window resize moves the measured row width away from the
/// one the budget used, and no other event happens: the row asks for
/// one more frame itself and settles on the new width; once settled it
/// redraws no more, the measured width matching the one the budget
/// used.
///
/// (Opening the file panel moves the row width too, but the panel's
/// own machinery — the file read's notify — supplies the redraw that
/// hides a missing settle, so the settle cannot be observed there; a
/// resize carries no other event.)
#[gpui_kit::test]
async fn a_window_resize_settles_the_row_to_the_new_width(
    cx: &mut TestAppContext,
) {
    // The same window as the tests above: the row at 567 px. The
    // resize goes below the dock's floor, where the dock keeps its
    // floor width — the row moves to 988 px.
    const W: f32 = 1288.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.sidebar_width_pref = Some(crate::theme::SIDEBAR_WIDTH_MIN);
            // The session with messages: the dock draws.
            let id = view.active.clone().expect("an active session");
            if let Some(chat) = view.sessions.get_mut(&id) {
                chat.folder = Some(format!("{CWD}/{}", "folder-name-segment-".repeat(6)));
            }
            // The long folder name keeps the folder at the budget's
            // floor; the model name binds at both row widths, so its
            // chip moves when the row's width moves.
            view.title_status = Some(crate::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: crate::title_status::ModelState::Up {
                    model: "shortmodel".to_string(),
                    engine: "Rust 0.12.0".to_string(),
                    model_file: None,
                    cards: None,
                    context: None,
                },
                separate: false,
            });
            view
        })
    })
    .await;
    // One user message moves the session to the dock card.
    cx.update(|app| {
        view.update(app, |v, _| {
            let state = v.active_state_mut().expect("the session");
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": "hello" } ] }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/end", "seq": 3, "time": "2026-12-25T00:00:00Z",
                "data": {}
            })));
        })
    });
    // Drain the frames that draw once at open (the gauge image's
    // loading-delay notify and anything else) until the render count
    // is stable: after the resize, the only frames left are the
    // window's own and — with the fix — the row's settle request. A
    // leftover frame would consume the row's new probe width and hide
    // a missing settle.
    let mut last = u64::MAX;
    let mut stable = 0;
    for _ in 0..60 {
        cx.run_until_parked();
        let rc = cx.update(|app| view.read(app).render_count);
        stable = if rc == last { stable + 1 } else { 0 };
        last = rc;
        if stable >= 5 {
            break;
        }
    }
    assert!(
        stable >= 5,
        "the window never settled before the resize: the render count \
         kept growing"
    );
    let chip_before = cx
        .update_window(handle, |_, window, _| {
            f32::from(window.find("model-control").bounds().size.width)
        })
        .unwrap();
    // The window resizes — the only event of the test.
    cx.update_window(handle, |_, window, _| {
        window.resize(size(px(800.), px(H)));
    })
    .unwrap();
    // One frame draws with the old budget (the probe holds the
    // last frame's width); the row's prepaint schedules the settle
    // callback. The test platform has no frame loop: deliver the
    // callback — it notifies the view — then drain: the settle
    // frame comes from that notify alone, and from nothing else.
    let scheduled = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.simulate_next_frame(cx)
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        scheduled >= 1,
        "the row did not ask for a settle frame after the width moved"
    );
    let chip_after = cx
        .update_window(handle, |_, window, _| {
            f32::from(window.find("model-control").bounds().size.width)
        })
        .unwrap();
    assert!(
        chip_after != chip_before,
        "the row did not settle on the new width: the model chip is \
         {chip_before} px before the resize and {chip_after} px after"
    );
    // Settled and still: with nothing changing the render count stops
    // growing — no frame asks for another when the measured width
    // matches the one the budget used.
    cx.update(|app| {
        view.update(app, |v, _| {
            v.render_count = 0;
        })
    });
    let mut last = u64::MAX;
    let mut stable = 0;
    for _ in 0..40 {
        cx.run_until_parked();
        let rc = cx.update(|app| view.read(app).render_count);
        stable = if rc == last { stable + 1 } else { 0 };
        last = rc;
        if stable >= 5 {
            break;
        }
    }
    assert!(
        stable >= 5,
        "the controls row keeps redrawing: the render count never settled"
    );
}

/// The early-write task: a two-agent turn where one agent begins its
/// piece early, on top of the other's unfinished work — the dock's task
/// list row prefixes the title with "early · ". At 1000 px and 1700 px
/// (the widest size the other tests use) every text stays inside its
/// cell: the title gives way with an ellipsis and never covers the
/// letter, the letter never covers the time, the letter and the time
/// draw whole inside the card, and the early title draws with its
/// prefix.
#[gpui_kit::test]
async fn the_early_row_texts_stay_inside_their_cells(cx: &mut TestAppContext) {
    const H: f32 = 800.;
    for w in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (_view, handle) = open_bare_view(cx, w, H, move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                // The narrowest dock: no sidebar, the whole width for the
                // dock.
                view.sidebar = false;
                view.active_state_mut().unwrap().items.push(Item {
                    kind: ItemKind::User,
                    text: "hola".into(),
                    tool: None,
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
                {
                    let state = view.active_state_mut().unwrap();
                    // A two-agent turn: B begins its piece 0 early, on top
                    // of A's unfinished work, and ends it; A writes piece
                    // 1 and it keeps running. The early write carries no
                    // helper of its own — the envelope goes inline.
                    state.apply(crate::state::AppMsg::Event(agent_pair_env(
                        100,
                        "pair/step",
                        serde_json::json!({
                            "agent": "B", "task": 0, "title": "Write the early piece",
                            "step": "write", "started": true, "early": true,
                        }),
                    )));
                    state.apply(crate::state::AppMsg::Event(agent_pair_env(
                        160_000,
                        "pair/step",
                        serde_json::json!({
                            "agent": "B", "task": 0, "title": "Write the early piece",
                            "step": "write", "started": false, "early": true,
                        }),
                    )));
                    state.apply(crate::state::AppMsg::Event(agent_pair_step(
                        100,
                        "A",
                        1,
                        "Write the other piece",
                        "write",
                        true,
                    )));
                    // The piece times from real epoch milliseconds: B's
                    // early write is 60 s ("1m 0s"), finished; A's write
                    // runs 30 s so far.
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .expect("the clock is after the epoch")
                        .as_millis() as u64;
                    let early_index = state
                        .pair_steps
                        .iter()
                        .find(|(_, step)| step.word == "write" && step.early)
                        .map(|(index, _)| *index)
                        .expect("the early write step");
                    let early = state.agent_step_mut(early_index).unwrap();
                    early.start = Some(now_ms - 60_000);
                    early.end = Some(now_ms);
                    let write_index = state
                        .pair_steps
                        .iter()
                        .find(|(_, step)| step.word == "write" && !step.early)
                        .map(|(index, _)| *index)
                        .expect("the write step");
                    state.agent_step_mut(write_index).unwrap().start =
                        Some(now_ms - 30_000);
                    state.todos = Some(vec![
                        TodoEntry {
                            content: "Write the early piece".into(),
                            status: TodoStatus::InProgress,
                        },
                        TodoEntry {
                            content: "a very long title that must give way with an ellipsis to the letter and the time at the row's right"
                                .into(),
                            status: TodoStatus::InProgress,
                        },
                    ]);
                }
                // The dock draws the unfolded list only.
                view.active_chat_mut().unwrap().todo_folded = false;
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
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {w} px"))
        };
        let card = get("todo-card");
        for row in 0..2 {
            let title = get(&format!("todo-row-{row}-title"));
            let letter = get(&format!("todo-row-{row}-letter"));
            let time = get(&format!("todo-row-{row}-time"));
            // The title gives way: its right edge stops before the
            // letter's left edge — it never covers the letter nor the
            // time.
            assert!(
                f32::from(title.origin.x) + f32::from(title.size.width)
                    <= f32::from(letter.origin.x) + 0.5,
                "row {row}: the title covers the letter at {w} px: {title:?} vs {letter:?}"
            );
            assert!(
                f32::from(letter.origin.x) + f32::from(letter.size.width)
                    <= f32::from(time.origin.x) + 0.5,
                "row {row}: the letter covers the time at {w} px: {letter:?} vs {time:?}"
            );
            // Every text of the row sits fully inside the card; the
            // letter and the time never shrink.
            for (el, name) in [(&title, "title"), (&letter, "letter"), (&time, "time")] {
                assert!(
                    f32::from(el.origin.x) >= f32::from(card.origin.x)
                        && f32::from(el.origin.x) + f32::from(el.size.width)
                            <= f32::from(card.origin.x) + f32::from(card.size.width),
                    "row {row}: the {name} is cut by the card at {w} px: {el:?} vs {card:?}"
                );
            }
            assert!(
                f32::from(letter.size.width) > 0. && f32::from(time.size.width) > 0.,
                "row {row}: the letter or the time collapsed at {w} px"
            );
        }
        // The early row draws its prefix: the title is at least as wide
        // as "early · Write the early piece" in the row's font (Dosis
        // semibold, TEXT_SMALL), minus a few px of slack — without the
        // prefix the title would be narrower.
        let ts = TextSystem::new(gpui_kit::platform::current_platform(true).text_system());
        register_embedded_fonts(&ts).expect("the embedded fonts must register");
        let mut f = font(DOSSIS_FAMILY);
        f.weight = FontWeight::SEMIBOLD;
        let id = ts.resolve_font(&f);
        let mut prefix_w = 0.;
        for ch in "early · Write the early piece".chars() {
            let adv = ts
                .advance(id, crate::theme::TEXT_SMALL, ch)
                .unwrap_or_else(|e| panic!("cannot measure {ch:?}: {e}"));
            prefix_w += f32::from(adv.width);
        }
        let early_title = get("todo-row-0-title");
        assert!(
            f32::from(early_title.size.width) + 4. >= prefix_w,
            "the early prefix is cut at {w} px: {prefix_w} px of text in {:?} of title",
            early_title
        );
    }
}
