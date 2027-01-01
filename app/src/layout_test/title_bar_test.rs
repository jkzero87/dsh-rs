use super::*;

/// Rustia redesign 1 (Juan 2026-12-24): one title bar across the whole
/// window. At 1364x900 with a 357 px sidebar and an 8-step task: the brand
/// cell's right edge equals the sidebar's right edge, no two cells overlap,
/// every cell ends inside the window and the seals draw. At 960x700 no two
/// cells overlap.
#[gpui_kit::test]
async fn title_bar_cells_fit_the_window(cx: &mut TestAppContext) {
    // The view both scenarios share: the 357 px sidebar preference (the
    // window's room clamps it), one user item so the task cell shows, an
    // 8-step task (two done, one in progress, five pending) and a title
    // status with a git text and one graphics card.
    let build = move |cap: Probe| {
        move |window: &mut Window, cx: &mut App| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = Some(357.);
                view.sidebar = true;
                view.active_state_mut().unwrap().items.push(Item {
                    kind: ItemKind::User,
                    text: "hola".into(),
                    tool: None,
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
                let mut todos = Vec::new();
                for i in 0..8 {
                    todos.push(TodoEntry {
                        content: format!("the task number {i}"),
                        status: match i {
                            0 | 1 => TodoStatus::Completed,
                            2 => TodoStatus::InProgress,
                            _ => TodoStatus::Pending,
                        },
                    });
                }
                view.active_state_mut().unwrap().todos = Some(todos);
                view.title_status = Some(crate::title_status::TitleStatus {
                    git: Some("main · 3 changed".into()),
                    gpus: vec![crate::title_status::GpuCard {
                        used_mb: 15_155,
                        total_mb: 16_384,
                        temp_c: 52,
                    }],
                    model: crate::title_status::ModelState::Up {
                        model: "qwen4-35b-a3b-nvfp4".into(),
                        engine: "Rust engine".into(),
                        model_file: None,
                        cards: None,
                        context: None,
                    },
                    separate: false,
                });
                view
            })
        }
    };
    // No two cells overlap: the x and y ranges of every pair stay apart,
    // and every cell ends inside the window it draws into.
    fn check_cells(capture: &Probe, width: f32, height: f32) {
        let bounds = capture.borrow();
        let get = |name: &str| {
            bounds
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("no bounds for `{name}`; captured: {:?}", bounds.keys().collect::<Vec<_>>()))
        };
        let cells: Vec<(&str, Bounds<Pixels>)> = vec![
            ("settings-button", get("settings-button")),
            ("brand-cell", get("brand-cell")),
            ("project-cell", get("project-cell")),
            ("task-cell", get("task-cell")),
            ("gpu-card-0", get("gpu-card-0")),
        ];
        for (i, (name_a, a)) in cells.iter().enumerate() {
            for (name_b, b) in &cells[i + 1..] {
                let a_right = f32::from(a.origin.x) + f32::from(a.size.width);
                let b_right = f32::from(b.origin.x) + f32::from(b.size.width);
                let a_bottom = f32::from(a.origin.y) + f32::from(a.size.height);
                let b_bottom = f32::from(b.origin.y) + f32::from(b.size.height);
                let overlap_x = f32::from(a.origin.x) < b_right && f32::from(b.origin.x) < a_right;
                let overlap_y = f32::from(a.origin.y) < b_bottom && f32::from(b.origin.y) < a_bottom;
                assert!(
                    !(overlap_x && overlap_y),
                    "`{name_a}` and `{name_b}` overlap: {a:?} vs {b:?}"
                );
            }
            let right = f32::from(a.origin.x) + f32::from(a.size.width);
            let bottom = f32::from(a.origin.y) + f32::from(a.size.height);
            assert!(
                a.size.width > px(0.) && right <= width && bottom <= height,
                "`{name_a}` does not end inside the {width}x{height} window: {a:?}"
            );
        }
    }
    // Scenario A: 1364x900 — the brand cell ends exactly at the sidebar's
    // right edge and the seals draw.
    let capture = probe();
    let (view, handle) = open_bare_view(cx, 1364., 900., build(capture.clone())).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    {
        let bounds = capture.borrow();
        let sidebar = bounds
            .get("sidebar")
            .cloned()
            .expect("no sidebar bounds");
        let brand = bounds
            .get("brand-cell")
            .cloned()
            .expect("no brand-cell bounds");
        let sidebar_right = f32::from(sidebar.origin.x) + f32::from(sidebar.size.width);
        let brand_right = f32::from(brand.origin.x) + f32::from(brand.size.width);
        assert!(
            (sidebar_right - brand_right).abs() <= 1.,
            "the brand cell does not end at the sidebar's right edge: {brand_right} vs {sidebar_right}"
        );
        let seals = bounds
            .get("title-seals")
            .cloned()
            .expect("no title-seals bounds");
        assert!(
            seals.size.width > px(0.),
            "the seals do not draw at 1364x900 with 8 steps: {seals:?}"
        );
    }
    check_cells(&capture, 1364., 900.);
    // The view must stay alive until the frames are drawn; drop it here so
    // the second window opens cleanly.
    drop(view);
    // Scenario B: 960x700 — no two cells overlap.
    let capture = probe();
    let (_view, handle) = open_bare_view(cx, 960., 700., build(capture.clone())).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    check_cells(&capture, 960., 700.);
}

/// The yin-yang task (Juan 2026-12-28): with exactly two cards the two GPU
/// cells become one taijitu cell — TITLE_H high. Title bar clean-up (Juan
/// 2026-12-31): the cell is CELL_W (330 px) wide. With any other number of
/// cards the old per-card cells stay.
#[gpui_kit::test]
async fn the_yinyang_cell_replaces_the_two_gpu_cards(cx: &mut TestAppContext) {
    let build = move |cap: Probe, gpus: Vec<crate::title_status::GpuCard>| {
        move |window: &mut Window, cx: &mut App| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar = true;
                view.title_status = Some(crate::title_status::TitleStatus {
                    git: None,
                    gpus,
                    model: crate::title_status::ModelState::Off,
                    separate: false,
                });
                view
            })
        }
    };
    // Two cards: one yin-yang cell, CELL_W wide and TITLE_H high; the old
    // per-card cells are gone.
    let capture = probe();
    let two = vec![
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
    ];
    let (view, handle) = open_bare_view(cx, 1364., 900., build(capture.clone(), two)).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    {
        let bounds = capture.borrow();
        let yy = bounds
            .get("gpu-yinyang")
            .cloned()
            .expect("no yin-yang cell with two cards");
        assert!(
            (f32::from(yy.size.width) - 330.).abs() <= 1.,
            "the yin-yang cell is not 330 px wide: {yy:?}"
        );
        assert!(
            (f32::from(yy.size.height) - f32::from(crate::theme::TITLE_H)).abs() <= 1.,
            "the yin-yang cell is not TITLE_H high: {yy:?}"
        );
        assert!(
            bounds.get("gpu-card-0").is_none(),
            "the old per-card cells stay with two cards"
        );
    }
    // The view must stay alive until the frame is drawn; drop it so the
    // second window opens cleanly.
    drop(view);
    // One card: the old cell is still there, and no yin-yang cell.
    let capture = probe();
    let one = vec![crate::title_status::GpuCard {
        used_mb: 15_155,
        total_mb: 16_384,
        temp_c: 52,
    }];
    let (_view, handle) = open_bare_view(cx, 1364., 900., build(capture.clone(), one)).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    {
        let bounds = capture.borrow();
        let c0 = bounds
            .get("gpu-card-0")
            .cloned()
            .expect("the old cell is gone with one card");
        assert!(
            (f32::from(c0.size.width) - 200.).abs() <= 1.,
            "the old cell is not 200 px wide with one card: {c0:?}"
        );
        assert!(
            bounds.get("gpu-yinyang").is_none(),
            "a yin-yang cell draws with one card"
        );
    }
}

/// GPU read error task (Juan 2026-12-31): when the read failed and no card
/// came, one cell of CELL_W (330 px) takes the yin-yang's place — inside
/// the window and clear of the task cell. With two cards and no error the
/// cell is not there.
#[gpui_kit::test]
async fn the_gpu_error_cell_takes_the_yinyang_place(cx: &mut TestAppContext) {
    let build =
        move |cap: Probe, error: Option<String>, gpus: Vec<crate::title_status::GpuCard>| {
            move |window: &mut Window, cx: &mut App| {
                cx.new(|cx| {
                    let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                    view.reading_width_pref = None;
                    view.sidebar = true;
                    view.gpu_error = error;
                    view.title_status = Some(crate::title_status::TitleStatus {
                        git: None,
                        gpus,
                        model: crate::title_status::ModelState::Off,
                        separate: false,
                    });
                    view
                })
            }
        };
    // The error, no cards: the cell is there — 330 px wide, ending inside
    // the window and clear of the task cell.
    let capture = probe();
    let (view, handle) = open_bare_view(
        cx,
        1364.,
        900.,
        build(
            capture.clone(),
            Some("Failed to initialize NVML: Driver/library version mismatch".into()),
            Vec::new(),
        ),
    )
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    {
        let bounds = capture.borrow();
        let err = bounds
            .get("gpu-error")
            .cloned()
            .expect("no gpu-error cell with an error and no cards");
        assert!(
            (f32::from(err.size.width) - 330.).abs() <= 1.,
            "the gpu-error cell is not 330 px wide: {err:?}"
        );
        let right = f32::from(err.origin.x) + f32::from(err.size.width);
        assert!(
            right <= 1364.,
            "the gpu-error cell ends outside the 1364 px window: {err:?}"
        );
        let task = bounds
            .get("task-cell")
            .cloned()
            .expect("no task-cell bounds");
        let task_right = f32::from(task.origin.x) + f32::from(task.size.width);
        let err_left = f32::from(err.origin.x);
        assert!(
            task_right <= err_left,
            "the gpu-error cell overlaps the task cell: task right {task_right}, cell left {err_left}"
        );
    }
    // The view must stay alive until the frame is drawn; drop it so the
    // second window opens cleanly.
    drop(view);
    // Two cards and no error: the cell is not there — the yin-yang is.
    let capture = probe();
    let two = vec![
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
    ];
    let (_view, handle) =
        open_bare_view(cx, 1364., 900., build(capture.clone(), None, two)).await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    {
        let bounds = capture.borrow();
        assert!(
            bounds.get("gpu-error").is_none(),
            "the gpu-error cell draws with two cards and no error"
        );
        assert!(
            bounds.get("gpu-yinyang").is_some(),
            "the yin-yang cell is gone with two cards and no error"
        );
    }
}

/// Neon over darkness point 4 (Juan 2026-12-24): at 1364x900 with a 357 px
/// sidebar, one GPU card — the real window's room — and a session whose
/// last turn ended "completed", the end sign fills the bar — 58 px high and
/// 335 px wide, centred over the task cell within 1 px on both axes, ending
/// above the cell's last 2 px and clear of the time — and the time and its
/// detail end 14 px from the cell's right edge, 1 px of tolerance.
#[gpui_kit::test]
async fn end_sign_centres_and_time_sits_at_the_right_edge(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, 1364., 900., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = Some(357.);
            view.sidebar = true;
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
            // One GPU card, like the title bar test: the cell's width is
            // the real window's room.
            view.title_status = Some(crate::title_status::TitleStatus {
                git: Some("main · 3 changed".into()),
                gpus: vec![crate::title_status::GpuCard {
                    used_mb: 15_155,
                    total_mb: 16_384,
                    temp_c: 52,
                }],
                model: crate::title_status::ModelState::Up {
                    model: "qwen4-35b-a3b-nvfp4".into(),
                    engine: "Rust engine".into(),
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
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let get = |name: &str| {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds for `{name}`; captured: {:?}", bounds.keys().collect::<Vec<_>>()))
    };
    let cell = get("task-cell");
    let sign = get("end-sign");
    let time = get("task-time");
    assert!(
        sign.size.width > px(0.) && sign.size.height > px(0.),
        "the end sign collapsed: {sign:?}"
    );
    // The sign's centre is the whole cell's centre, 1 px of tolerance.
    let cell_cx = f32::from(cell.origin.x) + f32::from(cell.size.width) / 2.;
    let cell_cy = f32::from(cell.origin.y) + f32::from(cell.size.height) / 2.;
    let sign_cx = f32::from(sign.origin.x) + f32::from(sign.size.width) / 2.;
    let sign_cy = f32::from(sign.origin.y) + f32::from(sign.size.height) / 2.;
    assert!(
        (sign_cx - cell_cx).abs() <= 1. && (sign_cy - cell_cy).abs() <= 1.,
        "the end sign does not centre over the task cell: sign ({sign_cx}, {sign_cy}) vs cell ({cell_cx}, {cell_cy})"
    );
    // The time ends 14 px from the cell's right edge.
    let cell_right = f32::from(cell.origin.x) + f32::from(cell.size.width);
    let time_right = f32::from(time.origin.x) + f32::from(time.size.width);
    assert!(
        (time_right - (cell_right - 14.)).abs() <= 1.,
        "the time does not end 14 px from the cell's right edge: {time_right} vs {}",
        cell_right - 14.
    );
    // The sign fills the bar: 58 px high — the 62 px bar less the 2 px
    // neon line — within 1 px, and 335 px wide (150.4 * 58 / 26), within
    // 2 px.
    assert!(
        (f32::from(sign.size.height) - 58.).abs() <= 1.,
        "the end sign is not 58 px high: {:?}",
        sign.size
    );
    assert!(
        (f32::from(sign.size.width) - 335.).abs() <= 2.,
        "the end sign is not 335 px wide: {:?}",
        sign.size
    );
    // It ends above the last 2 px of the task cell — the neon line.
    let sign_bottom = f32::from(sign.origin.y) + f32::from(sign.size.height);
    let cell_bottom = f32::from(cell.origin.y) + f32::from(cell.size.height);
    assert!(
        sign_bottom <= cell_bottom - 2.,
        "the end sign reaches into the neon line: sign bottom {sign_bottom}, cell bottom {cell_bottom}"
    );
    // It does not touch the time column.
    let sign_left = f32::from(sign.origin.x);
    let sign_right = f32::from(sign.origin.x) + f32::from(sign.size.width);
    let sign_top = f32::from(sign.origin.y);
    let time_left = f32::from(time.origin.x);
    let time_top = f32::from(time.origin.y);
    let time_bottom = f32::from(time.origin.y) + f32::from(time.size.height);
    let touches = sign_left < time_right
        && time_left < sign_right
        && sign_top < time_bottom
        && time_top < sign_bottom;
    assert!(
        !touches,
        "the end sign touches the time: sign ({sign_left}, {sign_top}..{sign_right}, {sign_bottom}) vs time ({time_left}, {time_top}..{time_right}, {time_bottom})"
    );
}

/// The end sign fills the bar (this task): the same view in a window narrow
/// enough that 58 px does not fit but 26 px does — the sign is lower than
/// 58 px, still centred over the task cell within 1 px on both axes, and
/// clear of the time column.
#[gpui_kit::test]
async fn the_end_sign_shrinks_in_a_narrow_window(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, 1200., 900., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = Some(357.);
            view.sidebar = true;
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
            // One GPU card, like the title bar test: the cell's width is
            // the real window's room.
            view.title_status = Some(crate::title_status::TitleStatus {
                git: Some("main · 3 changed".into()),
                gpus: vec![crate::title_status::GpuCard {
                    used_mb: 15_155,
                    total_mb: 16_384,
                    temp_c: 52,
                }],
                model: crate::title_status::ModelState::Up {
                    model: "qwen4-35b-a3b-nvfp4".into(),
                    engine: "Rust engine".into(),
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
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let get = |name: &str| {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds for `{name}`; captured: {:?}", bounds.keys().collect::<Vec<_>>()))
    };
    let cell = get("task-cell");
    let sign = get("end-sign");
    let time = get("task-time");
    // The sign is lower than 58 px — 58 px does not fit this narrow — and
    // it did not collapse.
    let sign_h = f32::from(sign.size.height);
    assert!(
        sign.size.width > px(0.) && sign_h > 0.,
        "the end sign collapsed: {sign:?}"
    );
    assert!(
        sign_h < 58.,
        "the end sign is not shorter than 58 px in the narrow window: {sign:?}"
    );
    // It is still centred over the task cell, 1 px of tolerance.
    let cell_cx = f32::from(cell.origin.x) + f32::from(cell.size.width) / 2.;
    let cell_cy = f32::from(cell.origin.y) + f32::from(cell.size.height) / 2.;
    let sign_cx = f32::from(sign.origin.x) + f32::from(sign.size.width) / 2.;
    let sign_cy = f32::from(sign.origin.y) + f32::from(sign.size.height) / 2.;
    assert!(
        (sign_cx - cell_cx).abs() <= 1. && (sign_cy - cell_cy).abs() <= 1.,
        "the end sign does not centre over the task cell: sign ({sign_cx}, {sign_cy}) vs cell ({cell_cx}, {cell_cy})"
    );
    // It does not touch the time column.
    let sign_left = f32::from(sign.origin.x);
    let sign_right = f32::from(sign.origin.x) + f32::from(sign.size.width);
    let sign_top = f32::from(sign.origin.y);
    let sign_bottom = f32::from(sign.origin.y) + f32::from(sign.size.height);
    let time_left = f32::from(time.origin.x);
    let time_right = f32::from(time.origin.x) + f32::from(time.size.width);
    let time_top = f32::from(time.origin.y);
    let time_bottom = f32::from(time.origin.y) + f32::from(time.size.height);
    let touches = sign_left < time_right
        && time_left < sign_right
        && sign_top < time_bottom
        && time_top < sign_bottom;
    assert!(
        !touches,
        "the end sign touches the time: sign ({sign_left}, {sign_top}..{sign_right}, {sign_bottom}) vs time ({time_left}, {time_top}..{time_right}, {time_bottom})"
    );
}

/// Big centred flames (Juan 2026-12-24): at 1364x900 with a 357 px
/// sidebar, one GPU card and a running session with 7 steps and a
/// "4–20m left" estimate — the real window's room: the seals are at
/// least 30 px high, the steps group's centre is the middle between the
/// cell's left padding and 12 px before the time column, within 1 px on
/// both axes, and vertically the cell's centre, the group does not touch
/// the time, and the group ends above the bottom 2 px of the title bar —
/// the neon line. Title bar clean-up (Juan 2026-12-31): the group fills
/// the space from the cell's left padding to 12 px before the time
/// column; its two lines keep the neon line clear.
#[gpui_kit::test]
async fn the_steps_group_centres_and_keeps_clear_of_the_time(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, 1364., 900., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = Some(357.);
            view.sidebar = true;
            view.active_state_mut().unwrap().items.push(Item {
                kind: ItemKind::User,
                text: "hola".into(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            });
            // 7 steps: three done, the fourth in progress, three pending.
            let mut todos = Vec::new();
            for i in 0..7 {
                todos.push(TodoEntry {
                    content: format!("the task number {i}"),
                    status: match i {
                        0..=2 => TodoStatus::Completed,
                        3 => TodoStatus::InProgress,
                        _ => TodoStatus::Pending,
                    },
                });
            }
            view.active_state_mut().unwrap().todos = Some(todos);
            // A turn running ten minutes. The sample's horizon is 22 m
            // and the turn's implied total 20 m at the 0.5 progress of
            // 3.5 of 7 steps: the estimate comes out "4–20m left".
            view.task_minutes = vec![10., 10., 20., 22., 24.];
            if let Some(chat) = view.active_chat_mut() {
                chat.running = true;
                chat.started = Some(Instant::now() - Duration::from_secs(600));
            }
            // One GPU card, like the title bar test: the cell's width is
            // the real window's room.
            view.title_status = Some(crate::title_status::TitleStatus {
                git: Some("main · 3 changed".into()),
                gpus: vec![crate::title_status::GpuCard {
                    used_mb: 15_155,
                    total_mb: 16_384,
                    temp_c: 52,
                }],
                model: crate::title_status::ModelState::Up {
                    model: "qwen4-35b-a3b-nvfp4".into(),
                    engine: "Rust engine".into(),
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
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let get = |name: &str| {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds for `{name}`; captured: {:?}", bounds.keys().collect::<Vec<_>>()))
    };
    let cell = get("task-cell");
    let group = get("steps-group");
    let seals = get("title-seals");
    let time = get("task-time");
    // The seals are at least 30 px high.
    assert!(
        f32::from(seals.size.height) >= 30.,
        "the seals are too small: {:?}",
        seals.size
    );
    // The group's centre: the middle between the cell's left padding
    // (14 px) and 12 px before the time column, 1 px of tolerance;
    // vertically the cell's centre, as today.
    let want_cx =
        (f32::from(cell.origin.x) + 14. + f32::from(time.origin.x) - 12.) / 2.;
    let cell_cy = f32::from(cell.origin.y) + f32::from(cell.size.height) / 2.;
    let group_cx = f32::from(group.origin.x) + f32::from(group.size.width) / 2.;
    let group_cy = f32::from(group.origin.y) + f32::from(group.size.height) / 2.;
    assert!(
        (group_cx - want_cx).abs() <= 1. && (group_cy - cell_cy).abs() <= 1.,
        "the steps group does not centre in its space: group ({group_cx}, {group_cy}) vs want ({want_cx}, {cell_cy})"
    );
    // The group does not touch the time.
    let group_left = f32::from(group.origin.x);
    let group_right = f32::from(group.origin.x) + f32::from(group.size.width);
    let group_top = f32::from(group.origin.y);
    let group_bottom = f32::from(group.origin.y) + f32::from(group.size.height);
    let time_left = f32::from(time.origin.x);
    let time_right = f32::from(time.origin.x) + f32::from(time.size.width);
    let time_top = f32::from(time.origin.y);
    let time_bottom = f32::from(time.origin.y) + f32::from(time.size.height);
    let touches = group_left < time_right
        && time_left < group_right
        && group_top < time_bottom
        && time_top < group_bottom;
    assert!(
        !touches,
        "the steps group touches the time: group ({group_left}, {group_top}..{group_right}, {group_bottom}) vs time ({time_left}, {time_top}..{time_right}, {time_bottom})"
    );
    // The group ends above the bottom 2 px of the title bar — the neon
    // line (Rustia name, Juan 2026-12-24).
    let bar = get("title-bar");
    let bar_bottom = f32::from(bar.origin.y) + f32::from(bar.size.height);
    assert!(
        group_bottom <= bar_bottom - 2.,
        "the steps group reaches into the neon line: group bottom {group_bottom}, title bar bottom {bar_bottom}"
    );
}

/// Title bar clean-up (Juan 2026-12-31): at 1392x1152 with a 324 px
/// sidebar, two GPU cards, 16 steps — 5 done, 2 in progress — and a
/// running turn with an estimate: "title-seals" exists, each flame is at
/// least 18 px, and the group does not touch the time nor leave the task
/// cell.
#[gpui_kit::test]
async fn the_flames_keep_their_place_with_sixteen_steps(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, 1392., 1152., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = Some(324.);
            view.sidebar = true;
            view.active_state_mut().unwrap().items.push(Item {
                kind: ItemKind::User,
                text: "hola".into(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            });
            // 16 steps: five done, two in progress, the rest pending.
            let mut todos = Vec::new();
            for i in 0..16 {
                todos.push(TodoEntry {
                    content: format!("the task number {i}"),
                    status: match i {
                        0..=4 => TodoStatus::Completed,
                        5..=6 => TodoStatus::InProgress,
                        _ => TodoStatus::Pending,
                    },
                });
            }
            view.active_state_mut().unwrap().todos = Some(todos);
            // A turn running ten minutes: the estimate shows.
            view.task_minutes = vec![10., 10., 20., 22., 24.];
            if let Some(chat) = view.active_chat_mut() {
                chat.running = true;
                chat.started = Some(Instant::now() - Duration::from_secs(600));
            }
            // Two cards: the yin-yang cell.
            view.title_status = Some(crate::title_status::TitleStatus {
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
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let get = |name: &str| {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds for `{name}`; captured: {:?}", bounds.keys().collect::<Vec<_>>()))
    };
    let cell = get("task-cell");
    let group = get("steps-group");
    let seals = get("title-seals");
    let time = get("task-time");
    // Every flame is at least 18 px: the flames are square, the row's
    // height is one flame.
    assert!(
        f32::from(seals.size.height) >= 18.,
        "the flames are smaller than 18 px: {:?}",
        seals.size
    );
    // The group does not touch the time.
    let group_left = f32::from(group.origin.x);
    let group_right = f32::from(group.origin.x) + f32::from(group.size.width);
    let group_top = f32::from(group.origin.y);
    let group_bottom = f32::from(group.origin.y) + f32::from(group.size.height);
    let time_left = f32::from(time.origin.x);
    let time_right = f32::from(time.origin.x) + f32::from(time.size.width);
    let time_top = f32::from(time.origin.y);
    let time_bottom = f32::from(time.origin.y) + f32::from(time.size.height);
    let touches = group_left < time_right
        && time_left < group_right
        && group_top < time_bottom
        && time_top < group_bottom;
    assert!(
        !touches,
        "the steps group touches the time: group ({group_left}, {group_top}..{group_right}, {group_bottom}) vs time ({time_left}, {time_top}..{time_right}, {time_bottom})"
    );
    // The group does not leave the task cell.
    let cell_left = f32::from(cell.origin.x);
    let cell_right = f32::from(cell.origin.x) + f32::from(cell.size.width);
    let cell_top = f32::from(cell.origin.y);
    let cell_bottom = f32::from(cell.origin.y) + f32::from(cell.size.height);
    assert!(
        group_left >= cell_left
            && group_right <= cell_right
            && group_top >= cell_top
            && group_bottom <= cell_bottom,
        "the steps group leaves the task cell: group ({group_left}, {group_top}..{group_right}, {group_bottom}) vs cell ({cell_left}, {cell_top}..{cell_right}, {cell_bottom})"
    );
}

// ---------------------------------------------------------------------------
// Rustia redesign 2 (Juan 2026-12-24): the logo above New session and a
// card per chat.
// ---------------------------------------------------------------------------

/// Rustia split buttons (Juan 2026-12-30): the title bar's two buttons each
/// do their own job and open no menu — a click on "settings-button" leaves
/// the same state Ctrl+, leaves, the settings panel open; a click on
/// "sidebar-hide" toggles the sidebar, the way Ctrl+B does.
#[gpui_kit::test]
async fn the_two_title_bar_buttons_act_without_a_menu(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            view.sidebar = true;
            view
        })
    })
    .await;

    // The state Ctrl+, leaves: the settings panel open, the sidebar as it
    // was.
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-,", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let via_key = cx.update(|app| {
        view.update(app, |v, _| (v.settings_open, v.sidebar))
    });
    assert!(
        via_key.0,
        "Ctrl+, did not open the settings panel"
    );

    // Close the panel again and click the button: the click must leave the
    // same state the key leaves.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| v.settings_open = false);
        window.render_frame(cx);
        window.click("settings-button", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let via_click = cx.update(|app| {
        view.update(app, |v, _| (v.settings_open, v.sidebar))
    });
    assert_eq!(
        via_key, via_click,
        "the settings button must leave the same state Ctrl+, leaves"
    );

    // No menu: neither of the old menu's items appears.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find_by_label("Hide sidebar").is_none()
                && window.try_find_by_label("Show sidebar").is_none(),
            "the settings button opened the old menu"
        );
    })
    .unwrap();

    // The hide button toggles the sidebar, as Ctrl+B does: hide, then show.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("sidebar-hide", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert!(
        !cx.update(|app| view.update(app, |v, _| v.sidebar)),
        "the hide button did not hide the sidebar"
    );
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("sidebar-hide", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.sidebar)),
        "the hide button did not show the sidebar again"
    );
}

/// No "New session" label without a name (Juan 2026-12-31): with the
/// sidebar hidden and no row for the active session the title bar shows
/// neither the name text nor the hairline; with a named row both are there.
/// The long name task (Juan 2026-12-31): with an 80-character label in a
/// 1920 px window the name stays at most 140 px wide and the last GPU cell
/// ends inside the window; in a 1400 px window the name is not there.
#[gpui_kit::test]
async fn the_title_bar_hides_the_session_name_when_the_session_has_no_row(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, 1920., HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            view.sidebar = false;
            // One GPU card: the bar's last cell, to check it ends inside
            // the window beside the 80-character name.
            view.title_status = Some(crate::title_status::TitleStatus {
                git: None,
                gpus: vec![crate::title_status::GpuCard {
                    used_mb: 15_155,
                    total_mb: 16_384,
                    temp_c: 52,
                }],
                model: crate::title_status::ModelState::Off,
                separate: false,
            });
            view
        })
    })
    .await;

    // No row: the name text and the hairline are both absent.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    {
        let bounds = capture.borrow();
        assert!(
            bounds.get("title-session-name").is_none()
                && bounds.get("title-session-hairline").is_none(),
            "the title bar shows the session name without a row"
        );
    }

    // A named row of 80 characters for the active session: both are there,
    // the name is at most 140 px wide and the last GPU cell ends inside the
    // 1920 px window.
    let active = cx
        .update(|app| view.update(app, |v, _| v.active.clone()))
        .expect("the bare view has an active session");
    let long_label = "long ".repeat(16);
    assert_eq!(long_label.chars().count(), 80);
    cx.update(|app| {
        view.update(app, |v, _| {
            v.rows.push(SessionRow {
                id: active,
                label: long_label,
                cwd: CWD.to_string(),
                updated: 0,
                running: false,
                waiting_approval: false,
                last_end: "completed".to_string(),
                worked_ms: 0,
                turns: 0,
                files_changed: None,
                added: None,
                removed: None,
                archived: false,
            });
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    {
        let bounds = capture.borrow();
        assert!(
            bounds.get("title-session-name").is_some()
                && bounds.get("title-session-hairline").is_some(),
            "the title bar hides the session name with a named row"
        );
        let name = bounds
            .get("title-session-name")
            .cloned()
            .expect("no title-session-name bounds");
        assert!(
            f32::from(name.size.width) <= 140.,
            "the 80-character name is wider than 140 px: {name:?}"
        );
        let gpu = bounds
            .get("gpu-card-0")
            .cloned()
            .expect("no gpu-card-0 bounds");
        assert!(
            f32::from(gpu.origin.x) + f32::from(gpu.size.width) <= 1920.,
            "the last GPU cell ends outside the 1920 px window: {gpu:?}"
        );
    }
    // The view must stay alive until the frame is drawn; drop it so the
    // second window opens cleanly.
    drop(view);

    // A window of 1400 px with the same named row: the name is not there.
    let capture = probe();
    let cap = capture.clone();
    let (view2, handle2) = open_bare_view(cx, 1400., HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            view.sidebar = false;
            view
        })
    })
    .await;
    let active = cx
        .update(|app| view2.update(app, |v, _| v.active.clone()))
        .expect("the bare view has an active session");
    cx.update(|app| {
        view2.update(app, |v, _| {
            v.rows.push(SessionRow {
                id: active,
                label: "long ".repeat(16),
                cwd: CWD.to_string(),
                updated: 0,
                running: false,
                waiting_approval: false,
                last_end: "completed".to_string(),
                worked_ms: 0,
                turns: 0,
                files_changed: None,
                added: None,
                removed: None,
                archived: false,
            });
        })
    });
    cx.update_window(handle2, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    {
        let bounds = capture.borrow();
        assert!(
            bounds.get("title-session-name").is_none(),
            "the title bar shows the session name in a 1400 px window"
        );
    }
}

/// The "+" button task (Juan 2026-12-30): with the sidebar hidden the title
/// bar carries a third button after the hide button, inside the same brand
/// cell — 42 x 42, 8 px from it — and a click starts a new session exactly
/// as Ctrl+N does; with the sidebar open the button is not there. The bars
/// task (Juan 2026-12-31): the two bars are the wrapper's children, 18 x 2
/// and 2 x 18, each centred on the plus button within 1 px.
#[gpui_kit::test]
async fn the_title_bar_plus_button_starts_a_new_session_when_the_sidebar_is_hidden(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            view.sidebar = false;
            view
        })
    })
    .await;

    // The button is there, 42 x 42, its left edge 8 px right of the hide
    // button's right edge.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let (plus, hide) = {
        let bounds = capture.borrow();
        (
            bounds
                .get("title-new-session")
                .cloned()
                .expect("no title-new-session bounds with the sidebar hidden"),
            bounds
                .get("sidebar-hide")
                .cloned()
                .expect("no sidebar-hide bounds with the sidebar hidden"),
        )
    };
    assert!(
        (f32::from(plus.size.width) - 42.).abs() <= 1.
            && (f32::from(plus.size.height) - 42.).abs() <= 1.,
        "the plus button is not 42 x 42: {plus:?}"
    );
    // The hide probe reports its content box, centred in the 42 px hide
    // square; the square's right edge is that box grown back to 42.
    let hide_right =
        f32::from(hide.origin.x) + f32::from(hide.size.width) + (42. - f32::from(hide.size.width)) / 2.;
    let gap = f32::from(plus.origin.x) - hide_right;
    assert!(
        (gap - 8.).abs() <= 1.,
        "the plus button is not 8 px right of the hide button: hide {hide:?}, \
         plus {plus:?}"
    );

    // The two bars (Juan 2026-12-31): 18 x 2 and 2 x 18, each centred on
    // the plus button's centre within 1 px.
    let (bar_h, bar_v) = {
        let bounds = capture.borrow();
        (
            bounds
                .get("title-plus-h")
                .cloned()
                .expect("no title-plus-h bounds with the sidebar hidden"),
            bounds
                .get("title-plus-v")
                .cloned()
                .expect("no title-plus-v bounds with the sidebar hidden"),
        )
    };
    let plus_cx = f32::from(plus.origin.x) + f32::from(plus.size.width) / 2.;
    let plus_cy = f32::from(plus.origin.y) + f32::from(plus.size.height) / 2.;
    for (name, bar, w, h) in [
        ("title-plus-h", &bar_h, 18., 2.),
        ("title-plus-v", &bar_v, 2., 18.),
    ] {
        assert!(
            (f32::from(bar.size.width) - w).abs() <= 1.
                && (f32::from(bar.size.height) - h).abs() <= 1.,
            "{name} is not {w} x {h}: {bar:?}"
        );
        let bar_cx = f32::from(bar.origin.x) + f32::from(bar.size.width) / 2.;
        let bar_cy = f32::from(bar.origin.y) + f32::from(bar.size.height) / 2.;
        assert!(
            (bar_cx - plus_cx).abs() <= 1. && (bar_cy - plus_cy).abs() <= 1.,
            "{name} is not centred on the plus button: bar ({bar_cx}, {bar_cy}) \
             vs plus ({plus_cx}, {plus_cy})"
        );
    }

    // The click starts a new session exactly as the ctrl-n assertion in the
    // READ test: the count grows by one and the new session is the one on
    // screen.
    let before = cx.update(|app| view.update(app, |v, _| (v.active.clone(), v.sessions.len())));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("title-new-session", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let after = cx.update(|app| view.update(app, |v, _| (v.active.clone(), v.sessions.len())));
    assert_eq!(
        after.1,
        before.1 + 1,
        "the plus button did not open a new session"
    );
    assert_ne!(
        after.0, before.0,
        "the plus button did not activate the new session"
    );

    // With the sidebar open the button is not there.
    cx.update(|app| view.update(app, |v, _| v.sidebar = true));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("title-new-session").is_none(),
            "the plus button is there with the sidebar open"
        );
    })
    .unwrap();
}

// ---------------------------------------------------------------------------
// The bigger New session button (Juan 2026-12-24): the 56 px button under
// the neon sign, and Ctrl+N.
// ---------------------------------------------------------------------------
