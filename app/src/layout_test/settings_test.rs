use super::*;

/// Sidebar task step 3: at three saved reading widths — a narrow drag
/// result, a wide preference and the default — the panel and the transcript
/// rows share the one text width, and nothing leaves the window. Window
/// dock task STEP 2: the composer rows moved to the bottom dock — the dock
/// spans the chat area (window minus sidebar) at every reading width, and
/// the composer rows fill the dock's width inside its 18 px padding.
#[gpui_kit::test]
async fn widths_from_preferences_line_up_panel_rows_and_composer(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    for (pref, expect_text) in [
        (Some(700.), 700.),
        (Some(900.), 900.),
        (None, crate::theme::READING_WIDTH_DEFAULT),
    ] {
        let capture = probe();
        let cap = capture.clone();
        let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                // The saved preference the test checks; the sidebar keeps
                // its default so the saved layout.json cannot leak in.
                view.reading_width_pref = pref;
                view.sidebar_width_pref = None;
                for i in 0..4 {
                    view.active_state_mut().unwrap().items.push(Item {
                        kind: ItemKind::AssistantText,
                        text: format!("row {i} with a line of text"),
                        tool: None,
                        open: false,
                        approval: None,
                        changes: None,
                        time: None,
                    });
                }
                view.scroller.update(cx, |s, cx| s.append(4, cx));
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
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {pref:?}"))
        };

        // Every region lies fully inside the window.
        for name in [
            "composer",
            "conversation",
            "chat-column",
            "chat-panel",
            "dock",
            "row-column",
            "sidebar",
        ] {
            let b = get(name);
            assert!(
                b.origin.x >= px(0.)
                    && b.origin.y >= px(0.)
                    && b.origin.x + b.size.width <= px(W)
                    && b.origin.y + b.size.height <= px(H),
                "`{name}` is outside the {W}px window at {pref:?}: {b:?}"
            );
        }

        // The panel covers the whole chat area: as wide as the chat column,
        // whatever the reading preference is.
        let column = get("chat-column");
        let panel = get("chat-panel");
        assert!(
            (f32::from(panel.size.width) - f32::from(column.size.width)).abs() <= 1.,
            "the panel is {panel:?}, not as wide as the column {column:?} at {pref:?}"
        );
        let column_centre = column.origin.x + column.size.width / 2.;
        let panel_centre = panel.origin.x + panel.size.width / 2.;
        assert!(
            (column_centre - panel_centre).abs() <= px(2.),
            "the panel is not centred at {pref:?}: column {column:?}, panel {panel:?}"
        );

        // The transcript rows still share the text width: never wider than
        // it, and the rows fill it.
        let rows = get("row-column");
        assert!(
            f32::from(rows.size.width) <= expect_text + f32::from(px(1.)),
            "the transcript rows are wider than {expect_text}px at {pref:?}: {rows:?}"
        );
        assert!(
            (f32::from(rows.size.width) - expect_text).abs() <= 1.,
            "the transcript rows do not fill the {expect_text}px column at {pref:?}: {rows:?}"
        );
        // Window dock task STEP 2, new dock step 1/3: the composer rows live
        // in the bottom dock now — in the left column, as wide as the column
        // minus its 18 px side padding each side. The column keeps the dock
        // minus the 420 px SPEED cell and the 1 px separator between them.
        // The dock spans the chat area: the chat column's width (window minus
        // sidebar), whatever the reading preference is.
        let composer = get("composer");
        let dock = get("dock");
        let speed = get("cell-speed");
        assert!(
            (f32::from(dock.size.width) - f32::from(column.size.width)).abs() <= 1.,
            "the dock does not span the chat area at {pref:?}: {dock:?} vs column {column:?}"
        );
        assert!(
            (f32::from(composer.size.width)
                - (f32::from(dock.size.width)
                    - f32::from(speed.size.width)
                    - 1.
                    - 36.))
                .abs() <= 2.,
            "the composer rows do not fill the left column at {pref:?}: {composer:?} vs {dock:?}"
        );

        // The sidebar keeps its default at this window size.
        let sidebar = get("sidebar");
        assert!(
            (f32::from(sidebar.size.width) - crate::theme::SIDEBAR_WIDTH_DEFAULT).abs() <= 1.,
            "the sidebar is {sidebar:?}, expected the default at {pref:?}"
        );
    }
}

/// Settings task part 1: a new session takes the effort and the permission
/// from the settings — with the effort at low and auto-approve on, the new
/// session is a low, Auto session.
#[gpui_kit::test]
async fn a_new_session_takes_the_effort_and_permission_from_the_settings(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // The settings say low effort and auto-approve; `default_effort` tracks
    // the settings effort (only `--effort` overrides it).
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.settings.effort = "low".to_string();
            v.default_effort = "low".to_string();
            v.settings.auto_approve = true;
            v.new_session(cx);
        });
    });

    let (effort, auto_approve) = cx.update(|app| {
        view.update(app, |v, _| {
            let active = v.active.clone().expect("the new session");
            let chat = v.sessions.get(&active).expect("the new chat");
            (chat.effort.clone(), chat.auto_approve)
        })
    });
    assert_eq!(
        effort, "low",
        "the new session did not take the settings effort"
    );
    assert!(
        auto_approve,
        "the new session did not take the settings permission"
    );
}

/// Settings task part 1: Ctrl+, opens the settings panel and Escape closes
/// it; the Escape that closes the panel does NOT stop a running turn.
#[gpui_kit::test]
async fn ctrl_comma_opens_the_settings_and_escape_closes_it_without_stopping(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            view
        })
    })
    .await;

    // The session on screen runs with a message waiting in the queue, and the
    // composer holds the focus, like in the running window, so the Escape
    // travels the input's escape action.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            let id = v.active.clone().expect("an active session");
            if let Some(chat) = v.sessions.get_mut(&id) {
                chat.running = true;
            }
            v.send("queued", window, cx);
            v.textarea.update(cx, |t, cx| t.focus(window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();

    // Ctrl+, opens the settings panel.
    cx.update_window(handle, |_, window, cx| {
        window.press("ctrl-,", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.settings_open)),
        "Ctrl+, did not open the settings panel"
    );

    // Escape closes the panel and does not stop the running turn.
    cx.update_window(handle, |_, window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let (open, running, queue) = cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("an active session");
            let chat = v.sessions.get(&id).expect("the chat");
            (v.settings_open, chat.running, chat.queue.clone())
        })
    });
    assert!(!open, "Escape did not close the settings panel");
    assert!(
        running,
        "the Escape that closed the panel stopped the running turn"
    );
    assert_eq!(
        queue,
        vec!["queued".to_string()],
        "the Escape that closed the panel changed the queue"
    );
}

/// Settings task part 1: the settings panel stays inside the chat column at
/// a 1364x900 window and at a 960x700 window.
#[gpui_kit::test]
async fn the_settings_panel_stays_inside_the_chat_column(cx: &mut TestAppContext) {
    for (width, height) in [(1364., 900.), (960., 700.)] {
        let capture = probe();
        let cap = capture.clone();
        let (_view, handle) = open_bare_view(cx, width, height, move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.settings_open = true;
                view
            })
        })
        .await;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let bounds = capture.borrow();
        let panel = bounds
            .get("settings-panel")
            .cloned()
            .expect("no settings-panel bounds");
        let column = bounds
            .get("chat-column")
            .cloned()
            .expect("no chat-column bounds");
        assert!(
            panel.origin.x >= column.origin.x
                && panel.origin.y >= column.origin.y
                && panel.origin.x + panel.size.width <= column.origin.x + column.size.width
                && panel.origin.y + panel.size.height <= column.origin.y + column.size.height,
            "the settings panel is outside the chat column at {width}x{height}: \
             panel {panel:?}, column {column:?}"
        );
    }
}

/// Settings fix (Juan 2026-12-24): a click on the overlay outside the card
/// closes Settings, the way the ✕ does; a click inside the card leaves it
/// open.
#[gpui_kit::test]
async fn a_click_outside_the_settings_card_closes_it_and_inside_leaves_it_open(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.settings_open = true;
            view
        })
    })
    .await;

    // The overlay's top-left corner is outside the centred card.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click_at("settings-overlay", gpui::point(px(8.), px(8.)), cx);
    })
    .unwrap();
    assert!(
        !cx.update(|app| view.update(app, |v, _| v.settings_open)),
        "a click on the overlay outside the card did not close Settings"
    );

    // Open again; the click lands in the card's title row, past any button,
    // and the card stops it before the overlay.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| v.settings_open = true);
        window.render_frame(cx);
        window.click_at("settings-panel", gpui::point(px(300.), px(30.)), cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.settings_open)),
        "a click inside the card closed Settings"
    );
}

/// Settings fix (Juan 2026-12-30): the title row stays fixed at the top of
/// the card while only the list of options scrolls under it. At 960x700 with
/// Settings open, scrolling the inner list to the bottom moves the list's
/// first section and leaves the header unmoved at the top of the card.
#[gpui_kit::test]
async fn the_settings_title_stays_fixed_while_the_list_scrolls(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.settings_open = true;
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let title = bounds
        .get("settings-title")
        .cloned()
        .expect("no settings-title bounds");
    let panel = bounds
        .get("settings-panel")
        .cloned()
        .expect("no settings-panel bounds");
    assert!(
        title.origin.y >= panel.origin.y && title.origin.y <= panel.origin.y + px(40.),
        "the settings title is not at the top of the card: {title:?}, {panel:?}"
    );
    let first_section = bounds
        .get("settings-first-section")
        .cloned()
        .expect("no settings-first-section bounds");
    drop(bounds);

    // Scroll the inner list down, far past its end: gpui scrolls down with a
    // negative y delta, and the offset clamps to the content's end.
    cx.update_window(handle, |_, window, cx| {
        window.scroll(
            "settings-scroll",
            ScrollDelta::Pixels(point(px(0.), px(-10_000.))),
            cx,
        );
    })
    .unwrap();

    let bounds = capture.borrow();
    let first_after = bounds
        .get("settings-first-section")
        .cloned()
        .expect("no settings-first-section bounds");
    assert!(
        f32::from(first_section.origin.y) - f32::from(first_after.origin.y) >= 100.,
        "the inner list did not scroll: {} -> {}",
        first_section.origin.y,
        first_after.origin.y
    );
    let title_after = bounds
        .get("settings-title")
        .cloned()
        .expect("no settings-title bounds");
    assert!(
        (f32::from(title_after.origin.y) - f32::from(title.origin.y)).abs() <= 1.
            && (f32::from(title_after.size.height) - f32::from(title.size.height)).abs() <= 1.,
        "the settings title moved when the list scrolled: {title:?} -> {title_after:?}"
    );
    assert!(
        title_after.origin.y >= panel.origin.y && title_after.origin.y <= panel.origin.y + px(40.),
        "the settings title is no longer at the top of the card: {title_after:?}"
    );
}

/// The settings button toggles (Juan 2026-12-31): a click on it while the
/// settings are open closes them.
#[gpui_kit::test]
async fn the_settings_button_click_closes_the_open_settings(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            view.settings_open = true;
            view
        })
    })
    .await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-button", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        !cx.update(|app| view.update(app, |v, _| v.settings_open)),
        "the settings button click did not close the open settings"
    );
}
