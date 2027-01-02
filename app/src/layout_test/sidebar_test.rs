use super::*;

/// Piece 10 step 4b: in a 900x600 window with 200 rows, the sidebar keeps
/// its 240 px and its row container inside the window (the rows scroll),
/// the controls stay inside the window, and hiding the sidebar widens the
/// input row.
#[gpui_kit::test]
async fn two_hundred_rows_scroll_the_sidebar_in_a_900x600_window(cx: &mut TestAppContext) {
    const W: f32 = 900.;
    const H: f32 = 600.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.rows = (0..200)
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
            view
        })
    })
    .await;

    let bounds = |name: &str| {
        capture
            .borrow()
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"))
    };

    // First frame: the sidebar is shown.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let sidebar = bounds("sidebar");
    let rows_box = bounds("session-rows");
    // The probe measures the sidebar div inside its 1 px right border.
    assert!(
        (f32::from(sidebar.size.width) - 240.).abs() <= 1.,
        "the sidebar is not ~240 px wide: {}",
        sidebar.size.width
    );
    assert!(
        rows_box.origin.y + rows_box.size.height <= px(H),
        "the row container extends below the window: {rows_box:?}"
    );
    for name in ["composer", "send", "footer"] {
        let b = bounds(name);
        assert!(
            b.origin.x + b.size.width <= px(W) && b.origin.y + b.size.height <= px(H),
            "`{name}` is outside the window: {b:?}"
        );
    }
    let composer_with_sidebar = bounds("composer").size.width;

    // Second frame: the sidebar is hidden.
    cx.update(|app| {
        view.update(app, |v, _| v.sidebar = false);
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let composer_without_sidebar = bounds("composer").size.width;
    assert!(
        composer_without_sidebar > composer_with_sidebar,
        "hiding the sidebar did not widen the composer card: {composer_with_sidebar} -> {composer_without_sidebar}"
    );
    let b = bounds("composer");
    assert!(
        b.origin.x + b.size.width <= px(W),
        "the widened composer card extends past the window: {b:?}"
    );
}

/// Sidebar cut task (Juan 2026-12-29): the reported title — a path whose
/// slashes gpui's line segmenter also breaks after — clamps to two lines at
/// the sidebar's width, and the drawn title stays inside its card: the
/// second line does not run out of the card without "…". The row carries the
/// title id, so `window.find` reads the drawn title's bounds.
#[gpui_kit::test]
async fn the_reported_title_stays_inside_the_sidebar_card(cx: &mut TestAppContext) {
    const W: f32 = 900.;
    const H: f32 = 600.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.rows.push(SessionRow {
                id: "reported".into(),
                label: "Create tools/think_measure.py (Python standard library only, one file): ..."
                    .into(),
                cwd: CWD.into(),
                updated: 0,
                running: false,
                waiting_approval: false,
                last_end: "completed".into(),
                // A task row (worked_ms >= TASK_ROW_MIN_WORKED_MS) so the
                // row renders the clamped two-line title.
                worked_ms: 120_000,
                turns: 1,
                files_changed: None,
                added: None,
                removed: None,
                archived: false,
            });
            view
        })
    })
    .await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let card = window.find("session-row-reported").bounds();
        let title = window.find("session-title-reported").bounds();
        // The drawn title lies inside the card on every edge: the second
        // line stays within the card instead of running out of it.
        assert!(
            title.origin.x >= card.origin.x
                && title.origin.y >= card.origin.y
                && title.origin.x + title.size.width <= card.origin.x + card.size.width
                && title.origin.y + title.size.height <= card.origin.y + card.size.height,
            "the drawn title is outside the card: title {title:?}, card {card:?}"
        );
    })
    .unwrap();
}

use gpui::{IndentAdjustment, LineFragment};

use crate::sidebar::clamp_title;

/// The sidebar clamp under GPUI itself (the clamp-title task): `clamp_title`
/// cuts a title that does not fit two lines, and a cut title that GPUI's own
/// line wrapper draws must still take at most two lines — the row's
/// `line_clamp(2)` cannot hide a third. A cut title (one ending in "…")
/// must take exactly two: the walk counted two, and a cut that left line 2
/// empty or pushed a third line would show here. So each title is clamped at the
/// title-column widths and handed to GPUI's own wrapper (`wrap_line`, the
/// wrapper every drawn line goes through) at the sidebar title's real font:
/// Dosis at weight 700 and the body size (`DOSSIS_FAMILY` + `FontWeight::BOLD`
/// + `TEXT_BODY`, theme.rs — the pair `task_row_children` styles the title
/// with and `sidebar.rs` measures every character with). The widths are
/// title-column widths: 176 is the minimum sidebar (240 less
/// `SIDEBAR_TITLE_COLUMN_OFFSET`, rows.rs), the rest wider sidebars.
#[gpui_kit::test]
fn the_clamped_sidebar_title_wraps_to_at_most_two_lines_under_gpui(
    cx: &mut TestAppContext,
) {
    let ts = cx.update(|app| app.text_system().clone());
    crate::theme::register_embedded_fonts(&ts).expect("the embedded fonts must register");
    // The row's font, resolved the way sidebar.rs resolves it.
    let mut title_font = font(crate::theme::DOSSIS_FAMILY);
    title_font.weight = FontWeight::BOLD;
    let font_id = ts.resolve_font(&title_font);
    let ts_measure = ts.clone();
    let measure = move |ch: char| -> f32 {
        ts_measure
            .advance(font_id, crate::theme::TEXT_BODY, ch)
            .map(|size| f32::from(size.width))
            .unwrap_or(0.)
    };
    let titles = [
        "Create tools/think_measure.py (Python standard library only, one file): ...",
        "Review /home/jkzero/dsh-rs/crates/dsh-agent/src/main.rs now",
        "Fix the /home and the .config folders of dsh-pair in the two-agent window",
        "Supercalifragilisticexpialidociousantidisestablishmentarianism",
    ];
    for width in [176., 200., 236., 300.] {
        for title in titles {
            let clamped = clamp_title(title, width, &measure);
            // GPUI's own wrapper over the clamped title at the column
            // width; the boundaries are the line breaks it draws at.
            let mut wrapper = ts.line_wrapper(title_font.clone(), crate::theme::TEXT_BODY);
            let breaks: Vec<usize> = wrapper
                .wrap_line(
                    &[LineFragment::text(&clamped)],
                    px(width),
                    IndentAdjustment::NoIndent,
                )
                .map(|b| b.ix)
                .collect();
            let lines = breaks.len() + 1;
            if clamped.ends_with('…') {
                assert_eq!(
                    lines, 2,
                    "the cut title takes {lines} lines at width {width}: {clamped:?} breaks at {breaks:?}"
                );
            } else {
                assert!(
                    lines <= 2,
                    "the clamped title takes {lines} lines at width {width}: {clamped:?} breaks at {breaks:?}"
                );
            }
        }
    }
}

/// Dock-polish task STEP 3: every text of both tooltips carries an explicit
/// colour that reads on the card — at least 4.5:1 against `nn_card_solid`,
/// the surface both cards draw on. [`row_tooltip_lines`] and
/// [`strip_tooltip_lines`] are the single sources the cards draw from, so
/// walking them checks every rendered span. The row's lines also pin the
/// shape: the title without its prefix, "~" for $HOME, the turn/worked/
/// finished line and the change report in the changes card's colours.
#[test]
fn tooltip_texts_carry_explicit_readable_colours() {
    // WCAG 2.1 relative luminance and contrast, the measure the theme's own
    // test guards with (theme.rs); the helpers are private there, so the
    // test carries its own copy.
    fn hsl_to_rgb(hsla: Hsla) -> (f32, f32, f32) {
        let h = hsla.h;
        let s = hsla.s;
        let l = hsla.l;
        let q = if l < 0.5 { l * (1. + s) } else { l + s - l * s };
        let p = 2. * l - q;
        let hue_to_rgb = |t: f32| -> f32 {
            let mut t = t;
            if t < 0. {
                t += 1.;
            }
            if t > 1. {
                t -= 1.;
            }
            if t < 1. / 6. {
                p + (q - p) * 6. * t
            } else if t < 1. / 2. {
                q
            } else if t < 2. / 3. {
                p + (q - p) * (2. / 3. - t) * 6.
            } else {
                p
            }
        };
        (hue_to_rgb(h + 1. / 3.), hue_to_rgb(h), hue_to_rgb(h - 1. / 3.))
    }
    fn luminance(c: Hsla) -> f32 {
        let lin = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = hsl_to_rgb(c);
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }
    fn contrast(fg: Hsla, bg: Hsla) -> f32 {
        let (a, b) = (luminance(fg), luminance(bg));
        let (light, dark) = if a > b { (a, b) } else { (b, a) };
        (light + 0.05) / (dark + 0.05)
    }

    let home = std::env::var("HOME").unwrap_or_default();
    let data = RowTooltip {
        id: "s1".into(),
        label: "Window: dock task".into(),
        path: format!("{home}/dsh-rs"),
        turns: 1,
        worked_ms: 36 * 60_000,
        clock: "17:47".into(),
        files_changed: Some(19),
        added: Some(2328),
        removed: Some(662),
    };
    let lines = row_tooltip_lines(&data);
    // Four lines: the title, the path, the stats, the change report.
    assert_eq!(lines.len(), 4);
    // Line 1: the label without its prefix, capitalised as the rows do.
    assert_eq!(lines[0][0].0, "Dock task");
    // Line 2: the path with "~" standing in for $HOME.
    assert_eq!(lines[1][0].0, "~/dsh-rs");
    assert_eq!(home_tilde(&home), "~");
    // Line 3: turns, worked time and the finish clock.
    assert_eq!(lines[2][0].0, "1 turn · 36m · finished 17:47");
    // Line 4: the change report, in the changes card's green and red.
    let files = &lines[3];
    assert_eq!(files[0].0, "19 files · ");
    assert_eq!(files[1].0, "+2328 ");
    assert_eq!(files[2].0, "−662");
    assert_eq!(files[1].1, crate::theme::nn_diff_add_fg());
    assert_eq!(files[2].1, crate::theme::nn_diff_del_fg());
    // Every span of both tooltips: explicit, non-empty, readable on the card.
    for (index, line) in lines.iter().enumerate() {
        for (text, color) in line {
            assert!(!text.is_empty(), "row tooltip line {index} has an empty text");
            let ratio = contrast(*color, crate::theme::nn_card_solid());
            assert!(
                ratio >= 4.5,
                "row tooltip line {index} ({text:?}) reads at {ratio:.2}:1 on the card"
            );
        }
    }
    for (text, color) in strip_tooltip_lines("38.5M more came from the cache") {
        assert!(!text.is_empty(), "the status tokens tooltip has an empty text");
        let ratio = contrast(color, crate::theme::nn_card_solid());
        assert!(
            ratio >= 4.5,
            "the status tokens tooltip ({text:?}) reads at {ratio:.2}:1 on the card"
        );
    }
}

/// Tooltips nobody can read (window task): the kit's own plain-text
/// tooltips take their ink from the theme's popover tokens — the window's
/// normal light ink on the solid card — and `PathTooltip` paints the same
/// pair itself. Both must read on the card at the 4.5:1 floor, next to the
/// row tooltip test above.
#[gpui_kit::test]
fn composer_tooltips_read_on_the_card(cx: &mut TestAppContext) {
    // The same WCAG helpers the test above carries (they are private there).
    fn hsl_to_rgb(hsla: Hsla) -> (f32, f32, f32) {
        let h = hsla.h;
        let s = hsla.s;
        let l = hsla.l;
        let q = if l < 0.5 { l * (1. + s) } else { l + s - l * s };
        let p = 2. * l - q;
        let hue_to_rgb = |t: f32| -> f32 {
            let mut t = t;
            if t < 0. {
                t += 1.;
            }
            if t > 1. {
                t -= 1.;
            }
            if t < 1. / 6. {
                p + (q - p) * 6. * t
            } else if t < 1. / 2. {
                q
            } else if t < 2. / 3. {
                p + (q - p) * (2. / 3. - t) * 6.
            } else {
                p
            }
        };
        (hue_to_rgb(h + 1. / 3.), hue_to_rgb(h), hue_to_rgb(h - 1. / 3.))
    }
    fn luminance(c: Hsla) -> f32 {
        let lin = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = hsl_to_rgb(c);
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }
    fn contrast(fg: Hsla, bg: Hsla) -> f32 {
        let (a, b) = (luminance(fg), luminance(bg));
        let (light, dark) = if a > b { (a, b) } else { (b, a) };
        (light + 0.05) / (dark + 0.05)
    }

    // The theme the window sets at startup (main.rs): the kit's dark mode,
    // then the Neon Nocturno repaint. `gpui_kit::init` registers the theme
    // registry the window's startup runs first too.
    cx.update(gpui_kit::init);
    cx.update(|app| {
        gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Dark, None, app);
        crate::theme::apply_neon_nocturno(app, false);
    });
    let (popover, popover_foreground) = cx.update(|app| {
        let theme = gpui_kit::component::Theme::global(app);
        (theme.popover, theme.popover_foreground)
    });
    // The kit tooltip's card is the window's solid card and its ink the
    // normal light ink — the pair the app's own tooltip cards paint.
    assert_eq!(popover, crate::theme::nn_card_solid());
    assert_eq!(popover_foreground, crate::theme::nn_ink());
    let kit_ratio = contrast(popover_foreground, popover);
    assert!(
        kit_ratio >= 4.5,
        "the kit tooltip reads at {kit_ratio:.2}:1 on its card"
    );
    // PathTooltip's explicit ink on the same card.
    let path_ratio = contrast(crate::theme::nn_ink(), crate::theme::nn_card_solid());
    assert!(
        path_ratio >= 4.5,
        "the path tooltip reads at {path_ratio:.2}:1 on the card"
    );
}

/// Dock-polish task STEP 3: the row hover state machine. A leave on a row
/// that is not hovered does nothing — moving the pointer across rows fires
/// leave-then-enter, and the leave of the old row must not clear the enter
/// of the new one. A leave on the hovered row bumps the generation, so the
/// scheduled 500 ms show finds its generation stale and draws nothing. The
/// test never waits for the timer: the generation guard is the behaviour.
#[gpui_kit::test]
async fn row_hover_leave_cancels_a_pending_tooltip(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let slot: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
    let cap = probe();
    let slot_build = slot.clone();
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
                    let view =
                        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()));
                    *slot_build.borrow_mut() = Some(view.clone());
                    view
                },
            )
        })
        .await
        .expect("open test window");
    let view = slot.borrow().clone().expect("the view was built");
    let data = RowTooltip {
        id: "s1".into(),
        label: "Window: dock task".into(),
        path: "/tmp".into(),
        turns: 1,
        worked_ms: 0,
        clock: "17:47".into(),
        files_changed: None,
        added: None,
        removed: None,
    };
    // A row got hovered: the show task is scheduled (it fires after 500 ms;
    // the test does not wait for it).
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| {
            v.row_hover = Some("s1".into());
            v.show_row_tooltip_after_delay(data, cx);
        })
    })
    .unwrap();
    // A leave on another row is ignored.
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| v.row_hover_leave("other", cx))
    })
    .unwrap();
    let hovered: Option<String> =
        cx.update(|app| view.update(app, |v, _| v.row_hover.clone()));
    assert_eq!(hovered.as_deref(), Some("s1"));
    // A leave on the hovered row clears it and bumps the generation.
    let generation: u64 = cx.update(|app| {
        view.update(app, |v, cx| {
            v.row_hover_leave("s1", cx);
            v.row_tooltip_generation
        })
    });
    assert!(generation >= 2, "the leave did not bump the generation");
    let hovered: Option<String> =
        cx.update(|app| view.update(app, |v, _| v.row_hover.clone()));
    assert_eq!(hovered, None);
    // No card on screen: the cancelled show draws nothing.
    let shown: bool = cx.update(|app| view.update(app, |v, _| v.row_tooltip.is_some()));
    assert!(!shown, "a cancelled show still drew its card");
}

// ---------------------------------------------------------------------------
// Sessions task STEP 1: real keystrokes in the layout test window with the
// `@`/`/` list open. The list opens by typing; the file rows are injected
// the way the engine's `files/list` answer would deliver them (the test
// window has no client, so the engine never answers on its own).
// ---------------------------------------------------------------------------

fn file_item(label: &str, detail: &str, path: &str, is_dir: bool) -> crate::popup::PopupItem {
    crate::popup::PopupItem {
        label: label.to_string(),
        detail: detail.to_string(),
        candidate: Some(crate::mentions::FileCandidate {
            path: path.to_string(),
            is_dir,
        }),
        matched: vec![],
        command: None,
    }
}

/// Type `@doc` so the file list opens, then give it two file rows: the
/// second one is what Down + Enter must accept.
async fn open_files_popup_with_two_rows(
    cx: &mut TestAppContext,
    view: Entity<ChatView>,
    handle: gpui_kit::AnyWindowHandle,
) {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("@doc", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let kind = cx.update(|app| view.update(app, |v, _| v.popup.kind));
    assert_eq!(
        kind,
        Some(crate::popup::PopupKind::Files),
        "typing `@doc` did not open the file list"
    );
    cx.update(|app| {
        view.update(app, |v, _| {
            v.popup.set_items(vec![
                file_item("first.md", "docs", "docs/first.md", false),
                file_item("second.md", "docs", "docs/second.md", false),
            ]);
        })
    });
}

/// Down then Enter inserts the second row's mention into the text box and
/// sends nothing: with the session initialized, a send would have gone
/// running (no client) and grown the queue or the transcript.
#[gpui_kit::test]
async fn down_then_enter_inserts_the_second_row_and_sends_nothing(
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
    open_files_popup_with_two_rows(cx, view.clone(), handle).await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("down", cx);
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let state = cx.update(|app| {
        view.update(app, |v, cx| {
            let value = v.textarea.update(cx, |t, _| t.value().to_string());
            let items = v.active_state_mut().map(|s| s.items.len()).unwrap_or(0);
            let (running, queue) = v
                .active_chat()
                .map(|chat| (chat.running, chat.queue.len()))
                .unwrap_or((false, 0));
            (value, v.popup.is_open(), items, running, queue)
        })
    });
    let (value, open, items, running, queue) = state;
    assert_eq!(
        value, "@docs/second.md ",
        "Enter did not insert the second row's mention"
    );
    assert!(!open, "accepting a file row closes the list");
    assert_eq!(items, 0, "the Enter sent something: the transcript grew");
    assert!(!running, "the Enter sent something: the session went running");
    assert_eq!(queue, 0, "the Enter sent something: the queue grew");
}

/// Esc closes the list and does NOT stop a running turn; a second Esc, with
/// the list closed, does stop it. The stop is visible: `stop` returns the
/// queue to the composer.
#[gpui_kit::test]
async fn escape_closes_the_list_then_a_second_escape_stops_the_turn(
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

    // The session on screen runs with a message waiting in the queue.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            let id = v.active.clone().expect("an active session");
            if let Some(chat) = v.sessions.get_mut(&id) {
                chat.running = true;
            }
            v.send("queued", window, cx);
        });
    })
    .unwrap();
    let (running, queue) = cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("an active session");
            let chat = v.sessions.get(&id).expect("the chat");
            (chat.running, chat.queue.clone())
        })
    });
    assert!(running, "the session did not go running");
    assert_eq!(queue, vec!["queued".to_string()], "the message did not queue");

    // Open the `@` list (no rows: without a client the engine never answers).
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("@", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.popup.is_open())),
        "typing `@` did not open the list"
    );

    // The first Esc closes the list and does not stop the running turn.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let (open, queue, draft) = cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            let chat = v.sessions.get(&id).expect("the chat");
            let draft = v.textarea.update(cx, |t, _| t.value().to_string());
            (v.popup.is_open(), chat.queue.clone(), draft)
        })
    });
    assert!(!open, "the first Esc did not close the list");
    assert_eq!(
        queue,
        vec!["queued".to_string()],
        "the first Esc stopped the running turn"
    );
    // The list closed around the `@` token: the text itself stays.
    assert_eq!(draft, "@", "the first Esc changed the composer");

    // The token goes away (as backspacing it would) so the next assertion
    // sees the queue alone.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("", window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();

    // A second Esc, with the list closed, stops it: the queue returns to the
    // composer.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let (queue, draft) = cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            let chat = v.sessions.get(&id).expect("the chat");
            let draft = v.textarea.update(cx, |t, _| t.value().to_string());
            (chat.queue.clone(), draft)
        })
    });
    assert!(queue.is_empty(), "the second Esc did not stop the turn");
    assert_eq!(
        draft, "queued",
        "the stopped turn did not return the queue to the composer"
    );
}

/// Tab accepts the selected row: the mention lands in the text box and the
/// list closes (a file row), nothing is sent.
#[gpui_kit::test]
async fn tab_accepts_the_selected_row(cx: &mut TestAppContext) {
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
    open_files_popup_with_two_rows(cx, view.clone(), handle).await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("tab", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let state = cx.update(|app| {
        view.update(app, |v, cx| {
            let value = v.textarea.update(cx, |t, _| t.value().to_string());
            let items = v.active_state_mut().map(|s| s.items.len()).unwrap_or(0);
            let running = v.active_chat().map(|chat| chat.running).unwrap_or(false);
            (value, v.popup.is_open(), items, running)
        })
    });
    let (value, open, items, running) = state;
    assert_eq!(
        value, "@docs/first.md ",
        "Tab did not insert the selected row's mention"
    );
    assert!(!open, "accepting a file row closes the list");
    assert_eq!(items, 0, "the Tab sent something: the transcript grew");
    assert!(!running, "the Tab sent something: the session went running");
}

/// `/he` + Enter completes `/help ` (the popup accepts the only match); the
/// next Enter runs it: one muted notice and a clean composer.
#[gpui_kit::test]
async fn he_then_enter_completes_help_and_the_next_enter_runs_it(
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

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input("/he", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let labels: Vec<String> = cx.update(|app| {
        view.update(app, |v, _| {
            v.popup
                .items
                .iter()
                .map(|item| item.label.clone())
                .collect()
        })
    });
    assert_eq!(
        labels,
        vec!["/help".to_string()],
        "`/he` did not filter the command list to /help"
    );

    // Enter completes "/help " and closes the list.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let value = cx.update(|app| {
        view.update(app, |v, cx| v.textarea.update(cx, |t, _| t.value().to_string()))
    });
    assert_eq!(value, "/help ", "Enter did not complete `/help `");
    assert!(
        !cx.update(|app| view.update(app, |v, _| v.popup.is_open())),
        "accepting the command left the list open"
    );

    // The next Enter runs it.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let (value, notices) = cx.update(|app| {
        view.update(app, |v, cx| {
            let value = v.textarea.update(cx, |t, _| t.value().to_string());
            let notices = v
                .active_state_mut()
                .map(|s| {
                    s.items
                        .iter()
                        .filter(|item| item.kind == ItemKind::Notice)
                        .map(|item| item.text.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            (value, notices)
        })
    });
    assert_eq!(value, "", "the command ran: the composer should be clean");
    assert_eq!(notices.len(), 1, "the command did not leave one muted line");
    assert!(
        notices[0].starts_with("Commands:"),
        "the muted line is not the help: {}",
        notices[0]
    );
}
// ---------------------------------------------------------------------------
// Sessions task STEP 3: the sidebar's search field, the row menu, the
// in-place rename, the archive toggle and the export.
// ---------------------------------------------------------------------------

/// The fake engine of the session-action tests: `session/list` reads the
/// items from `list_file` at request time (the test rewrites the file
/// between phases, so a refresh after an update can carry the new state),
/// `session/search` echoes the query into one snippet — and answers the
/// query `aaa` a second late, so a late answer has something to lose the
/// race with — and `session/update` / `session/export` answer OK / with a
/// fixed path. Every frame lands in `record`.
fn spawn_session_actions_server(record: &str, list_file: &str) -> Client {
    let opts = ClientOpts {
        // The fake server never touches the directory; /tmp always exists.
        cwd: "/tmp".into(),
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: "xhigh".into(),
        max_tokens: 8192,
    };
    let script = format!(
        r#"
REC='{}'
LIST='{}'
while read -r line; do
  printf '%s\n' "$line" >> "$REC"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *initialize*)
      resp="{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"protocolVersion\":1,\"agent\":{{\"name\":\"dsh-fake\"}}}}}}"
      ;;
    *session/list*)
      items=$(cat "$LIST" | tr -d '\n')
      resp="{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"items\":$items,\"taskMinutes\":[]}}}}"
      ;;
    *session/search*)
      q=$(printf '%s' "$line" | sed -n 's/.*"query":"\([^"]*\)".*/\1/p')
      if [ "$q" = "aaa" ]; then sleep 1; fi
      resp="{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"items\":[{{\"sessionId\":\"sess-beta\",\"label\":\"Beta chat\",\"cwd\":\"/tmp/dsh-layout-test/beta\",\"updatedAt\":2000,\"snippet\":\"match for $q\"}}]}}}}"
      ;;
    *session/update*)
      resp="{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{}}}}"
      ;;
    *session/export*)
      resp="{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"path\":\"/tmp/dsh-layout-test/Downloads/export-test.md\"}}}}"
      ;;
    *)
      resp="{{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{{\"ok\":true}}}}"
      ;;
  esac
  printf '%s\n' "$resp"
done
"#,
        record, list_file
    );
    Client::spawn_with("/bin/sh", &["-c", &script], &opts)
        .expect("spawn session-actions fake server")
}

/// The three sessions the tests serve: two live in
/// `/tmp/dsh-layout-test/alpha` (one by label, one by folder) and one in
/// `beta`. The filter word `alpha` finds the first and the third; `ñandú`
/// finds none of them by label or folder — only a conversation hit can
/// surface it.
fn action_list_items() -> &'static str {
    r#"[
      {"sessionId":"sess-alpha","label":"Alpha work","cwd":"/tmp/dsh-layout-test/alpha","updatedAt":1000,"turns":1,"lastEnd":"completed"},
      {"sessionId":"sess-beta","label":"Beta chat","cwd":"/tmp/dsh-layout-test/beta","updatedAt":2000,"turns":1,"lastEnd":"completed"},
      {"sessionId":"sess-gamma","label":"Gamma notes","cwd":"/tmp/dsh-layout-test/alpha","updatedAt":3000,"turns":1,"lastEnd":"completed"}
    ]"#
}

fn write_action_list(dir: &std::path::Path, items: &str) -> String {
    let path = dir.join("list.json");
    std::fs::write(&path, items).expect("write the fake session list");
    path.to_string_lossy().to_string()
}

/// A session-actions test window: the fake server wired in, and the list
/// read (three rows) before the test body runs.
async fn open_session_actions_view(
    cx: &mut TestAppContext,
    record: &str,
    list_file: &str,
) -> (Entity<ChatView>, gpui_kit::AnyWindowHandle) {
    let client = spawn_session_actions_server(record, list_file);
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, Some(client), CWD.into(), probe());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view
        })
    })
    .await;
    pump_view_until(cx, &view, "the session list arrived", |v| {
        v.rows.len() == 3
    });
    (view, handle)
}

/// The search field filters the rows by label and folder at once: `alpha`
/// keeps the session called Alpha and the one that ran in the alpha folder;
/// Esc clears the field and brings every row back; `gamma` keeps the one
/// called Gamma.
#[gpui_kit::test]
async fn the_search_field_filters_rows_by_label_and_folder(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            for (id, label, cwd) in [
                ("sess-alpha", "Alpha work", "/tmp/dsh-layout-test/alpha"),
                ("sess-beta", "Beta chat", "/tmp/dsh-layout-test/beta"),
                ("sess-gamma", "Gamma notes", "/tmp/dsh-layout-test/alpha"),
            ] {
                view.rows.push(SessionRow {
                    id: id.into(),
                    label: label.into(),
                    cwd: cwd.into(),
                    updated: 0,
                    running: false,
                    waiting_approval: false,
                    last_end: "completed".into(),
                    worked_ms: 0,
                    turns: 1,
                    files_changed: None,
                    added: None,
                    removed: None,
                    archived: false,
                });
            }
            view
        })
    })
    .await;
    // Focus the field the way Ctrl+K would, then type with real keystrokes.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.session_search.update(cx, |s, cx| s.focus(window, cx));
        });
        window.render_frame(cx);
        window.input("alpha", cx);
    })
    .unwrap();
    // The field emits Change; the subscription that syncs the filter runs
    // on the executor.
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let visible = view.update(cx, |v, _| {
            v.rows
                .iter()
                .map(|row| (row.id.clone(), v.row_visible(row)))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            visible,
            vec![
                ("sess-alpha".to_string(), true),
                ("sess-beta".to_string(), false),
                ("sess-gamma".to_string(), true),
            ],
            "the filter must match on label and folder at once"
        );
        // The hidden row is gone from the tree, the visible ones are there.
        assert!(
            window.try_find("session-row-sess-beta").is_none(),
            "a filtered-out row must leave the tree"
        );
        assert!(
            window.try_find("session-row-sess-alpha").is_some(),
            "the visible row must be in the tree"
        );

        // Esc clears the field and the filter.
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let (value, filter, visible) = view.update(cx, |v, cx| {
            (
                v.session_search.read(cx).value(),
                v.session_filter.clone(),
                v.rows.iter().filter(|row| v.row_visible(row)).count(),
            )
        });
        assert_eq!(value, "", "Esc must clear the search field");
        assert_eq!(filter, "", "Esc must clear the live filter");
        assert_eq!(visible, 3, "every row must come back");
        // A label word keeps the row it names.
        window.input("gamma", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let visible = view.update(cx, |v, _| {
            v.rows
                .iter()
                .filter(|row| v.row_visible(row))
                .map(|row| row.id.clone())
                .collect::<Vec<_>>()
        });
        assert_eq!(visible, vec!["sess-gamma".to_string()]);
    })
    .unwrap();
}

/// Ctrl+K focuses the search field from anywhere in the window: the composer
/// holds the focus (as it does from the moment the window opens), Ctrl+K moves
/// it to the sidebar's search field.
#[gpui_kit::test]
async fn ctrl_k_focuses_the_search_field(cx: &mut TestAppContext) {
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), probe());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view.initialized = true;
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        // The composer holds the focus, like in the running window.
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.focus(window, cx));
        });
        window.render_frame(cx);
        let before = view.update(cx, |v, cx| {
            v.session_search
                .read(cx)
                .presentation()
                .focus_handle()
                .is_focused(window)
        });
        assert!(!before, "the search field must not start focused");
        // A real keystroke: the binding registered by `ChatView::new` moves the
        // focus from the composer to the sidebar's search field.
        window.press("ctrl-k", cx);
        window.render_frame(cx);
        let focused = view.update(cx, |v, cx| {
            v.session_search
                .read(cx)
                .presentation()
                .focus_handle()
                .is_focused(window)
        });
        assert!(focused, "Ctrl+K must focus the sidebar's search field");
    })
    .unwrap();
}

/// Sessions task STEP 3 (a): a query no row's label or folder matches goes to
/// `session/search` after the debounce pause; the hits the live filter does
/// not already show appear under an "IN CONVERSATIONS" header with their
/// snippet. The hit here is found by its content alone, so the row itself is
/// filtered out and only the conversation row shows.
#[gpui_kit::test]
async fn a_content_only_hit_appears_under_in_conversations(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "dsh-rs-session-search-conversations-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create the test dir");
    let _folder = TempFolder::new(dir.clone());
    let rec = dir.join("frames.txt");
    let list = write_action_list(&dir, action_list_items());
    let record = rec.to_string_lossy().to_string();
    let list_path = list.clone();
    let (view, handle) = open_session_actions_view(cx, &record, &list_path).await;

    // A word no label or folder contains: only a conversation hit can surface
    // it. Focus the field the way Ctrl+K would, then type with real keystrokes.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.session_search.update(cx, |s, cx| s.focus(window, cx));
        });
        window.render_frame(cx);
        window.input("ñandú", cx);
    })
    .unwrap();

    // The kit runs the background clock, so the 300 ms debounce does not
    // elapse on its own: let the Change subscription arm the ask, then advance
    // the clock past the pause so the timer fires and the ask goes out.
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(400));
    cx.run_until_parked();

    // The engine answers on its own thread; wait for the hit, never for time.
    pump_view_until(cx, &view, "the conversation-search answer", |v| {
        !v.search_hits.is_empty()
    });

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // No row matches "ñandú", so the hit shows only under IN CONVERSATIONS.
        assert!(
            window.try_find("in-conversations").is_some(),
            "the IN CONVERSATIONS section must appear for a content-only hit"
        );
        assert!(
            window.try_find("in-conversation-sess-beta").is_some(),
            "the conversation hit must be listed under the header"
        );
        assert!(
            window.try_find("session-row-sess-beta").is_none(),
            "a hit found by content alone must not also show as a row"
        );
        // The span split that paints the match in cyan is unit-tested in
        // search_filter_and_snippet_spans; here the section and its row are
        // what matter.
    })
    .unwrap();
}

/// Sessions task STEP 3 (a): a late answer for an older query is dropped. The
/// field moved on — a newer generation and a newer filter — so the stale
/// answer must not replace the hits the newer query already folded in.
#[gpui_kit::test]
async fn a_late_search_answer_for_an_older_query_is_dropped(cx: &mut TestAppContext) {
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), probe());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view
        })
    })
    .await;

    // The field settled on "bbb" (generation 5) and its answer folded in.
    let bbb = serde_json::json!({
        "items": [{ "sessionId": "sess-bbb", "label": "Bbb", "snippet": "match for bbb" }]
    });
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.session_filter = "bbb".to_string();
            v.search_generation = 5;
            v.on_session_search_response("bbb", 5, Some(bbb), cx);
        })
    });
    let before = cx.update(|app| view.update(app, |v, _| v.search_hits.clone()));
    assert_eq!(before.len(), 1, "the newer answer must fold in");

    // A LATE answer for the older query "aaa" (generation 1) arrives now.
    let aaa = serde_json::json!({
        "items": [{ "sessionId": "sess-aaa", "label": "Aaa", "snippet": "match for aaa" }]
    });
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_session_search_response("aaa", 1, Some(aaa), cx);
        })
    });

    let after = cx.update(|app| view.update(app, |v, _| v.search_hits.clone()));
    assert_eq!(after.len(), 1, "the late answer must not add hits");
    assert_eq!(after[0].session_id, "sess-bbb", "the newer hits must stay");
    assert!(
        after[0].snippet.contains("bbb"),
        "the newer snippet must not be replaced by the late one"
    );
}

/// Render frames until the kit menu item with this accessible label is
/// observed. The menu draws in a deferred layer, so the caller parks the
/// executor first (the menu only lands once the deferred pass runs); this
/// then normally finds it on the first frame and fails loudly if it never
/// opened.
fn menu_item(window: &mut Window, label: &str, cx: &mut App) -> ElementSnapshot {
    for _ in 0..12 {
        window.render_frame(cx);
        if let Some(item) = window.try_find_by_label(label) {
            return item;
        }
    }
    panic!("the row menu never offered {label:?}")
}

/// Sessions task STEP 3 (b): right click on a row opens the row menu — Rename,
/// Archive and Export — the kit menu. The menu is drawn in a deferred layer,
/// so the executor is parked after the press before the items are looked for.
/// Opening the menu closes the hover tooltip. `row_hover` stays set so a
/// "⋯" dropdown keeps its trigger element (only the tooltip card goes away).
#[gpui_kit::test]
async fn row_menu_opens_from_a_right_click(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "dsh-rs-session-actions-rightclick-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create the test dir");
    let _folder = TempFolder::new(dir.clone());
    let rec = dir.join("frames.txt");
    let list = write_action_list(&dir, action_list_items());
    let record = rec.to_string_lossy().to_string();
    let list_path = list.clone();
    let (view, handle) = open_session_actions_view(cx, &record, &list_path).await;

    // Hover first: the row registers the hover, which opening the menu must
    // clear — that is the "the tooltip closes when the menu opens" behaviour.
    cx.update_window(handle, |_, window, cx| {
        window.hover("session-row-sess-beta", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let hovered = cx.update(|app| view.update(app, |v, _| v.row_hover.clone()));
    assert_eq!(
        hovered.as_deref(),
        Some("sess-beta"),
        "hovering a row must register it before the menu opens"
    );

    // Put a tooltip card on screen so that closing it by the menu is
    // observable (the delayed show itself is not waited for).
    cx.update(|app| {
        view.update(app, |v, _| {
            v.row_tooltip = Some(RowTooltip {
                id: "sess-beta".into(),
                label: "Beta chat".into(),
                path: "/tmp/dsh-layout-test/beta".into(),
                turns: 0,
                worked_ms: 0,
                clock: "17:47".into(),
                files_changed: None,
                added: None,
                removed: None,
            });
        });
    });
    let tooltip_before = cx.update(|app| view.update(app, |v, _| v.row_tooltip.is_some()));
    assert!(
        tooltip_before,
        "the tooltip card must be on screen before the menu opens"
    );

    // Right click: the context menu opens in a deferred layer.
    cx.update_window(handle, |_, window, cx| {
        window.right_click("session-row-sess-beta", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        let rename = menu_item(window, "Rename", cx);
        let archive = menu_item(window, "Archive", cx);
        let export = menu_item(window, "Export", cx);
        // A non-archived, non-running session offers a live Archive (the kit
        // reports "not disabled" as None, "disabled" as Some(true)).
        assert_ne!(
            archive.disabled(),
            Some(true),
            "Archive must be enabled for a non-archived, non-running session"
        );
        // Every menu item sits inside the window.
        for item in [&rename, &archive, &export] {
            let b = item.bounds();
            assert!(
                b.origin.y >= px(0.) && b.origin.x >= px(0.),
                "a menu item lies outside the window: {b:?}"
            );
        }
    })
    .unwrap();

    // Opening the menu closed the tooltip card that was on screen.
    let tooltip = cx.update(|app| view.update(app, |v, _| v.row_tooltip.clone()));
    assert!(
        tooltip.is_none(),
        "the hover tooltip must close when the menu opens"
    );
}

/// Sessions task STEP 3 (b): the "⋯" button that appears on hover opens the
/// same menu, and clicking it does not open the session (the wrapper stops the
/// press from reaching the row's own click).
#[gpui_kit::test]
async fn row_menu_opens_from_the_hover_dots_button(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "dsh-rs-session-actions-dots-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create the test dir");
    let _folder = TempFolder::new(dir.clone());
    let rec = dir.join("frames.txt");
    let list = write_action_list(&dir, action_list_items());
    let record = rec.to_string_lossy().to_string();
    let list_path = list.clone();
    let (view, handle) = open_session_actions_view(cx, &record, &list_path).await;

    // Hover the row: the "⋯" button appears, then click it.
    cx.update_window(handle, |_, window, cx| {
        window.hover("session-row-sess-beta", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("row-more-sess-beta").is_some(),
            "the hover \"⋯\" button must appear on the row"
        );
        window.click("row-more-sess-beta", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        menu_item(window, "Rename", cx);
        menu_item(window, "Archive", cx);
        menu_item(window, "Export", cx);
    })
    .unwrap();

    // The press opened the menu, not the session: the active session is
    // untouched (it was never sess-beta).
    let active = cx.update(|app| view.update(app, |v, _| v.active.clone()));
    assert_ne!(
        active.as_deref(),
        Some("sess-beta"),
        "clicking the \"⋯\" button must not open the session, got {active:?}"
    );
}

/// The pure pieces of the search field: the filter matches label and folder
/// case-insensitively, the snippet's match span is exactly the query, and
/// the export file name is the label plus the local date.
#[test]
fn search_filter_and_snippet_spans() {
    let row = SessionRow {
        id: "s".into(),
        label: "El ñandú y la mañana".into(),
        cwd: "/home/jkzero/projects/MAÑANA".into(),
        updated: 0,
        running: false,
        waiting_approval: false,
        last_end: "completed".into(),
        worked_ms: 0,
        turns: 1,
        files_changed: None,
        added: None,
        removed: None,
        archived: false,
    };
    assert!(crate::session_actions::row_matches_filter(&row, ""));
    assert!(crate::session_actions::row_matches_filter(&row, "ñandú"));
    assert!(crate::session_actions::row_matches_filter(&row, "MAÑANA"));
    assert!(crate::session_actions::row_matches_filter(&row, "la"));
    assert!(!crate::session_actions::row_matches_filter(&row, "nope"));
    // The snippet's spans: the match in cyan, the rest muted, joined back
    // into the snippet.
    let spans =
        crate::session_actions::snippet_spans("el ñandú comió a las ocho", "ñandú");
    assert_eq!(spans.len(), 3, "before, match, after");
    assert!(!spans[0].1, "the text before the match is muted");
    assert!(spans[1].1, "the match is cyan");
    assert_eq!(spans[1].0, "ñandú");
    assert!(!spans[2].1);
    assert_eq!(
        spans.iter().map(|(t, _)| t.as_str()).collect::<String>(),
        "el ñandú comió a las ocho"
    );
    // A query with no match in the snippet keeps it whole and muted.
    let spans = crate::session_actions::snippet_spans("sin palabra", "zzz");
    assert_eq!(spans.len(), 1);
    assert!(!spans[0].1);
    // The export file name: the label with the unsafe characters turned
    // into dashes, plus the local date.
    let name = crate::session_actions::export_file_name("El ñandú: mañana!");
    assert!(
        name.starts_with("El ñandú- mañana-"),
        "got {name}"
    );
    assert!(name.ends_with(".md"));
    let today = crate::session_actions::local_date_string();
    assert!(name.ends_with(&format!("{today}.md")), "got {name}");
    let empty = crate::session_actions::export_file_name("");
    assert_eq!(empty, format!("session-{today}.md"), "got {empty}");
    assert_eq!(today.len(), 10, "the date is YYYY-MM-DD: {today}");
    assert!(
        today.chars().filter(|c| *c == '-').count() == 2,
        "the date is YYYY-MM-DD: {today}"
    );
}

/// With a 357 px sidebar: the logo has the New session button's left and
/// right edges and ends above it; two neighbouring cards do not touch; and
/// every card is inside the sidebar. The window is 1200 px wide so the
/// 357 px preference survives the resolve (room = width - 688).
#[gpui_kit::test]
async fn the_sidebar_logo_and_cards_line_up_at_357(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, 1200., 700., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.sidebar_width_pref = Some(357.);
            view.sidebar = true;
            // Two quick-chat rows in the same group (both updated at the
            // epoch, so both land in the same group with one heading above
            // them): they are neighbours.
            view.rows.push(SessionRow {
                id: "s1".into(),
                label: "One".into(),
                cwd: CWD.into(),
                updated: 0,
                running: false,
                waiting_approval: false,
                last_end: "completed".into(),
                worked_ms: 0,
                turns: 1,
                files_changed: None,
                added: None,
                removed: None,
                archived: false,
            });
            view.rows.push(SessionRow {
                id: "s2".into(),
                label: "Two".into(),
                cwd: CWD.into(),
                updated: 0,
                running: false,
                waiting_approval: false,
                last_end: "completed".into(),
                worked_ms: 0,
                turns: 1,
                files_changed: None,
                added: None,
                removed: None,
                archived: false,
            });
            view
        })
    })
    .await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    // The sidebar must have resolved to the 357 px preference.
    let button = cx
        .update_window(handle, |_, window, _cx| {
            window
                .try_find("new-session")
                .map(|item| item.bounds())
                .expect("no New session button")
        })
        .unwrap();

    let bounds = cx.update(|app| view.update(app, |v, _| v.bounds_probe.borrow().clone()));
    let logo = bounds
        .get("sidebar-logo")
        .cloned()
        .expect("no sidebar-logo bounds");
    let card_one = bounds
        .get("session-row-s1")
        .cloned()
        .expect("no first card bounds");
    let card_two = bounds
        .get("session-row-s2")
        .cloned()
        .expect("no second card bounds");
    let sidebar = bounds
        .get("sidebar")
        .cloned()
        .expect("no sidebar bounds");
    assert!(
        (f32::from(sidebar.size.width) - 357.).abs() <= 1.,
        "the sidebar did not resolve to 357 px: {sidebar:?}"
    );

    // The logo takes the button's left and right edges — 8 px from each
    // side of the sidebar — and ends above the button.
    let logo_left = f32::from(logo.origin.x);
    let logo_right = f32::from(logo.origin.x) + f32::from(logo.size.width);
    let button_left = f32::from(button.origin.x);
    let button_right = f32::from(button.origin.x) + f32::from(button.size.width);
    assert!(
        (logo_left - button_left).abs() <= 1. && (logo_right - button_right).abs() <= 1.,
        "the logo does not take the New session button's edges: \
         logo [{logo_left}, {logo_right}], button [{button_left}, {button_right}]"
    );
    let logo_bottom = f32::from(logo.origin.y) + f32::from(logo.size.height);
    assert!(
        logo_bottom <= f32::from(button.origin.y),
        "the logo does not end above the New session button: \
         logo bottom {logo_bottom}, button top {}",
        button.origin.y
    );

    // The two neighbouring cards do not touch: the 10 px of list gap keeps
    // them apart. (The probe bounds of a bordered div report inset by its
    // 1 px border, so the reported gap reads 12 px for the 10 px layout
    // gap — the spec's requirement is that the cards do not touch.)
    let one_bottom = f32::from(card_one.origin.y) + f32::from(card_one.size.height);
    let two_top = f32::from(card_two.origin.y);
    assert!(
        two_top > one_bottom,
        "the neighbouring cards touch: first card bottom {one_bottom}, \
         second card top {two_top}"
    );

    // Every card is inside the sidebar.
    let sidebar_left = f32::from(sidebar.origin.x);
    let sidebar_right = f32::from(sidebar.origin.x) + f32::from(sidebar.size.width);
    let sidebar_top = f32::from(sidebar.origin.y);
    let sidebar_bottom = f32::from(sidebar.origin.y) + f32::from(sidebar.size.height);
    for (name, card) in [("s1", card_one), ("s2", card_two)] {
        let left = f32::from(card.origin.x);
        let right = f32::from(card.origin.x) + f32::from(card.size.width);
        let top = f32::from(card.origin.y);
        let bottom = f32::from(card.origin.y) + f32::from(card.size.height);
        assert!(
            left >= sidebar_left
                && right <= sidebar_right
                && top >= sidebar_top
                && bottom <= sidebar_bottom,
            "the card `{name}` is outside the sidebar: {card:?} vs sidebar {sidebar:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Rustia name (Juan 2026-12-24): the name centred over the whole sidebar.
// ---------------------------------------------------------------------------

/// The name is an absolute layer over the whole sidebar width: at 1364x900
/// with a 357 px sidebar its centre is the sidebar's centre within 1 px —
/// the width's centre, the layer sitting over the title bar's group — and
/// it does not touch the menu button; at the 240 px minimum the two do not
/// touch either. At 310 px the letters are 140 px wide, within 1 px, with
/// at least 30 px of air on each side up to the buttons.
#[gpui_kit::test]
async fn the_brand_name_centres_over_the_sidebar_and_clears_the_button(
    cx: &mut TestAppContext,
) {
    for sidebar_width in [357., 310., 240.] {
        let capture = probe();
        let cap = capture.clone();
        let (_view, handle) = open_bare_view(cx, 1364., 900., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = Some(sidebar_width);
                view.sidebar = true;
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
        let name = get("brand-name");
        let settings = get("settings-button");
        let hide = get("sidebar-hide");
        let name_left = f32::from(name.origin.x);
        let name_right = name_left + f32::from(name.size.width);
        let name_top = f32::from(name.origin.y);
        let name_bottom = name_top + f32::from(name.size.height);
        // The name touches neither of the two title bar buttons.
        for (button_name, button) in [
            ("settings-button", &settings),
            ("sidebar-hide", &hide),
        ] {
            let button_left = f32::from(button.origin.x);
            let button_right = button_left + f32::from(button.size.width);
            let button_top = f32::from(button.origin.y);
            let button_bottom = button_top + f32::from(button.size.height);
            let touches = name_left < button_right
                && button_left < name_right
                && name_top < button_bottom
                && button_top < name_bottom;
            assert!(
                !touches,
                "the name touches `{button_name}` at {sidebar_width} px: \
                 name [{name_left}, {name_top}..{name_right}, {name_bottom}] vs \
                 button [{button_left}, {button_top}..{button_right}, {button_bottom}]"
            );
        }
        if sidebar_width == 310. {
            // At 310 px the letters are 140 px wide and keep at least 30 px
            // of air on each side up to the two buttons.
            assert!(
                (f32::from(name.size.width) - 140.).abs() <= 1.,
                "the letters are not 140 px wide at 310 px: {name:?}"
            );
            let settings_right =
                f32::from(settings.origin.x) + f32::from(settings.size.width);
            let air_left = name_left - settings_right;
            let air_right = f32::from(hide.origin.x) - name_right;
            assert!(
                air_left >= 30. && air_right >= 30.,
                "the letters do not keep 30 px of air at 310 px: \
                 left {air_left}, right {air_right}"
            );
        }
        if sidebar_width == 357. {
            // The name's centre is the whole sidebar's width's centre.
            let sidebar = get("sidebar");
            let sidebar_cx =
                f32::from(sidebar.origin.x) + f32::from(sidebar.size.width) / 2.;
            let name_cx = name_left + f32::from(name.size.width) / 2.;
            assert!(
                (name_cx - sidebar_cx).abs() <= 1.,
                "the name does not centre over the sidebar at 357 px: \
                 name centre {name_cx}, sidebar centre {sidebar_cx}"
            );
        }
    }
}

/// The bigger New session button task: at a 357 px and at a 240 px sidebar
/// the "new-session" button is 56 px high and starts at least 14 px under
/// the neon sign ("sidebar-logo"), and Ctrl+N opens a new session like the
/// click does.
#[gpui_kit::test]
async fn the_new_session_button_is_56_px_high_and_ctrl_n_opens_a_session(
    cx: &mut TestAppContext,
) {
    for sidebar_width in [357., 240.] {
        let capture = probe();
        let cap = capture.clone();
        let (view, handle) = open_bare_view(cx, 1364., 900., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.sidebar_width_pref = Some(sidebar_width);
                view.sidebar = true;
                view
            })
        })
        .await;

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();

        // The sidebar resolved to the preference.
        let sidebar = {
            let bounds = capture.borrow();
            bounds
                .get("sidebar")
                .cloned()
                .expect("no sidebar bounds")
        };
        assert!(
            (f32::from(sidebar.size.width) - sidebar_width).abs() <= 1.,
            "the sidebar did not resolve to {sidebar_width} px: {sidebar:?}"
        );

        let button = cx
            .update_window(handle, |_, window, _cx| {
                window
                    .try_find("new-session")
                    .map(|item| item.bounds())
                    .expect("no New session button")
            })
            .unwrap();

        // The button is 56 px high...
        assert!(
            (f32::from(button.size.height) - 56.).abs() <= 1.,
            "the New session button is not 56 px high at {sidebar_width} px: \
             {button:?}"
        );
        // ...and starts at least 14 px under the neon sign.
        let logo = {
            let bounds = capture.borrow();
            bounds
                .get("sidebar-logo")
                .cloned()
                .expect("no sidebar-logo bounds")
        };
        let logo_bottom = f32::from(logo.origin.y) + f32::from(logo.size.height);
        let button_top = f32::from(button.origin.y);
        assert!(
            button_top - logo_bottom >= 14.,
            "the New session button starts less than 14 px under the neon \
             sign at {sidebar_width} px: sign bottom {logo_bottom}, button \
             top {button_top}"
        );

        // Ctrl+N opens a new session from anywhere in the window, the same
        // as the click: the session count grows by one and the new session
        // is the one on screen.
        let before = cx.update(|app| view.update(app, |v, _| (v.active.clone(), v.sessions.len())));
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx| {
                v.textarea.update(cx, |t, cx| t.focus(window, cx));
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.press("ctrl-n", cx);
            window.render_frame(cx);
        })
        .unwrap();
        let after = cx.update(|app| view.update(app, |v, _| (v.active.clone(), v.sessions.len())));
        assert_eq!(
            after.1,
            before.1 + 1,
            "Ctrl+N did not open a new session at {sidebar_width} px"
        );
        assert_ne!(
            after.0, before.0,
            "Ctrl+N did not activate the new session at {sidebar_width} px"
        );
    }
}

/// The 2026-12-26 task STEP 2: the cost of one frame, by part. A 1700x800
/// window, a session with 60 transcript items, and the sidebar at 0, 50 and
/// 263 rows: 20 frames of warm-up, then 200 frames with `cx.notify()` before
/// each one, and the median frame time prints in ms. Then the same at 263
/// rows with the sidebar hidden. The rule, fixed before the run: the sidebar
/// is confirmed if hiding it with 263 rows removes at least half of the
/// frame's time.
#[ignore]
#[gpui_kit::test]
async fn frame_cost(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // 60 transcript items — the same empty rows the 50-item test
            // uses: no markdown text system needed.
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

    // One configuration: 20 frames of warm-up, then 200 frames, each
    // preceded by a notify; the median frame time in ms.
    fn measure(cx: &mut TestAppContext, view: &Entity<ChatView>, handle: gpui_kit::AnyWindowHandle, label: &str) -> f64 {
        let mut times: Vec<f64> = Vec::new();
        for _ in 0..20 {
            cx.update(|app| {
                view.update(app, |_, cx| cx.notify());
            });
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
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
                    window.render_frame(cx);
                    start.elapsed()
                })
                .unwrap();
            times.push(elapsed.as_secs_f64() * 1000.0);
        }
        times.sort_by(|a, b| a.total_cmp(b));
        let median = times[times.len() / 2];
        println!("frame_cost {label}: median frame {median:.2} ms");
        median
    }

    set_rows(cx, &view, 0);
    measure(cx, &view, handle, "0 rows");
    set_rows(cx, &view, 50);
    measure(cx, &view, handle, "50 rows");
    set_rows(cx, &view, 263);
    let full = measure(cx, &view, handle, "263 rows");
    cx.update(|app| {
        view.update(app, |v, _| v.sidebar = false);
    });
    let hidden = measure(cx, &view, handle, "263 rows, sidebar hidden");

    let removed = full - hidden;
    println!(
        "frame_cost verdict: hiding the sidebar removes {removed:.2} ms of the \
         {full:.2} ms frame ({:.1}%)",
        removed / full * 100.0
    );
}

// ---------------------------------------------------------------------------
// The 2026-12-26 task STEP 1: the needle's frame cost, measured before the
// split. The needle sibling below draws what the future `NeedleView` draws —
// the needle polygon, the rate number and the hub cap — and the shell holds
// it beside a cached `ChatView`, the shape the split would take.
// ---------------------------------------------------------------------------

/// The 2026-12-26 status line task: the running row's status line
/// ("RUNNING STEP n/m · elapsed · time left", no prefix) leaves 8 px between
/// its text and the clock — the text cut with an ellipsis when it still
/// does not fit, the clock never shrinking — at the sidebar's default width
/// and at its narrowest.
#[gpui_kit::test]
async fn the_status_line_text_clears_the_clock(cx: &mut TestAppContext) {
    const W: f32 = 1400.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            // The running row: a long label with a prefix (the title
            // above carries it; the status line leaves it out).
            view.rows.push(SessionRow {
                id: "sess-run".into(),
                label: "dsh-rs: a very long task title that wraps around".into(),
                cwd: CWD.into(),
                updated: 0,
                running: true,
                waiting_approval: false,
                last_end: "open".into(),
                worked_ms: 0,
                turns: 1,
                files_changed: None,
                added: None,
                removed: None,
                archived: false,
            });
            // The session behind the row: the turn started 8 s ago, the
            // task list has four steps and the estimate's samples exist,
            // so the status line draws step text, elapsed and time left.
            view.sessions.insert(
                "sess-run".into(),
                crate::SessionChat::new(
                    crate::state::ChatState::new(CWD),
                    crate::SessionKind::Created,
                    Some(CWD.to_string()),
                    "xhigh".to_string(),
                ),
            );
            if let Some(chat) = view.sessions.get_mut("sess-run") {
                chat.running = true;
                chat.started = Some(Instant::now() - Duration::from_secs(8));
                let mut todos = Vec::new();
                for i in 0..4 {
                    todos.push(TodoEntry {
                        content: format!("the task number {i}"),
                        status: if i == 0 {
                            TodoStatus::Completed
                        } else {
                            TodoStatus::Pending
                        },
                    });
                }
                chat.state.todos = Some(todos);
            }
            view.task_minutes = vec![10.0, 20.0, 30.0, 70.0, 75.0];
            view
        })
    })
    .await;
    // The sidebar at its default width, then at its narrowest: the text's
    // box ends at least 8 px before the clock's box.
    for (width, name) in [
        (crate::theme::SIDEBAR_WIDTH_DEFAULT, "default"),
        (crate::theme::SIDEBAR_WIDTH_MIN, "narrowest"),
    ] {
        view.update(cx, |v, _cx| v.sidebar_width_pref = Some(width));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let bounds = capture.borrow();
        let get = |key: &str| -> Bounds<Pixels> {
            bounds
                .get(key)
                .cloned()
                .unwrap_or_else(|| panic!("no bounds captured for `{key}` at the {name} sidebar"))
        };
        let text = get("status-text-sess-run");
        let clock = get("status-clock-sess-run");
        let text_end = f32::from(text.origin.x) + f32::from(text.size.width);
        let clock_start = f32::from(clock.origin.x);
        assert!(
            clock_start - text_end >= 8. - 0.5,
            "the {name} sidebar's status line leaves too little room: text ends at \
             {text_end}, the clock starts at {clock_start} (text {text:?}, clock {clock:?})"
        );
    }
}
