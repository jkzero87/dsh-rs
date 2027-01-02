use super::*;
use crate::model_control::AgentsHomeLock;

/// Attach-button task (Juan 2026-12-25): the "+ Attach" button wears the
/// chip — its height equals the effort control's height in both cards, the
/// start card and the dock card — and it stays inside the card with the
/// file panel open, where the dock narrows and the controls row keeps to
/// one line (the folder and model names shrink with an ellipsis).
#[gpui_kit::test]
async fn the_attach_button_matches_the_effort_control_in_both_cards(
    cx: &mut TestAppContext,
) {
    // 1400x800: with the sidebar open the room leaves the file panel its
    // share and the chat column its floor, so the dock stays on screen
    // with the panel open.
    const W: f32 = 1400.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // The start card: the empty session draws it. The attach button and
    // the effort control share one height, and the button stays inside
    // the card.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let card = capture
            .borrow()
            .get("composer")
            .cloned()
            .expect("the start card drew no bounds");
        let attach = window.find("attach-files").bounds();
        let effort = window.find("effort-control").bounds();
        assert_eq!(
            attach.size.height,
            effort.size.height,
            "the attach button and the effort control differ in the start card: attach {attach:?}, effort {effort:?}"
        );
        assert_bounds_inside("the attach button in the start card", attach, card);
    })
    .unwrap();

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

    // The dock card: the same height match, inside the same card.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let card = capture
            .borrow()
            .get("composer")
            .cloned()
            .expect("the dock card drew no bounds");
        let attach = window.find("attach-files").bounds();
        let effort = window.find("effort-control").bounds();
        assert_eq!(
            attach.size.height,
            effort.size.height,
            "the attach button and the effort control differ in the dock card: attach {attach:?}, effort {effort:?}"
        );
        assert_bounds_inside("the attach button in the dock card", attach, card);
    })
    .unwrap();

    // The file panel open: the dock narrows and the controls row wraps.
    // The button keeps its height and stays inside the card.
    std::fs::create_dir_all(CWD).expect("create the test dir");
    let file = format!("{CWD}/attach-button-panel.txt");
    std::fs::write(&file, "one line\n").expect("write the file-panel fixture");
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| v.open_file(file, 0, None, cx));
        window.render_frame(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.file_panel.is_some())),
        "open_file did not open the file panel"
    );
    cx.update_window(handle, |_, window, _| {
        let card = capture
            .borrow()
            .get("composer")
            .cloned()
            .expect("the dock card drew no bounds");
        let attach = window.find("attach-files").bounds();
        let effort = window.find("effort-control").bounds();
        assert_eq!(
            attach.size.height,
            effort.size.height,
            "the attach button and the effort control differ with the file panel open: attach {attach:?}, effort {effort:?}"
        );
        assert_bounds_inside(
            "the attach button with the file panel open",
            attach,
            card,
        );
    })
    .unwrap();
}

/// Design task step 6: a width sweep. At 600, 1000 and 1700 px the reading
/// column stays centred in the chat column (filling it when the window is too
/// narrow), nothing overlaps, and the composer stays visible at the bottom
/// with 200 transcript rows.
async fn reading_layout_holds_at_width(cx: &mut TestAppContext, width: f32) {
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, width, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // Sidebar task step 3: the test must not depend on the saved
            // layout.json — the defaults show.
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            // 200 transcript rows: a long reading column that must scroll
            // while the composer and footer stay visible.
            for i in 0..200 {
                view.active_state_mut().unwrap().items.push(Item {
                    kind: if i % 2 == 0 {
                        ItemKind::AssistantText
                    } else {
                        ItemKind::User
                    },
                    text: format!("message {i} with a row of text"),
                    tool: None,
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
            }
            view.scroller.update(cx, |s, cx| s.append(200, cx));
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

    // Every measured region lies fully inside the window and has a size.
    for name in ["composer", "send", "conversation", "chat-column", "chat-panel"] {
        let b = get(name);
        assert!(
            b.size.width > px(0.) && b.size.height > px(0.),
            "`{name}` collapsed to zero size at {width}px: {b:?}"
        );
        assert!(
            b.origin.x >= px(0.)
                && b.origin.y >= px(0.)
                && b.origin.x + b.size.width <= px(width)
                && b.origin.y + b.size.height <= px(H),
            "`{name}` is outside the {width}px window: {b:?}"
        );
    }
    if let Some(b) = bounds.get("footer") {
        assert!(
            b.origin.x >= px(0.)
                && b.origin.y >= px(0.)
                && b.origin.x + b.size.width <= px(width)
                && b.origin.y + b.size.height <= px(H),
            "the footer is outside the {width}px window: {b:?}"
        );
    }

    // Nothing overlaps vertically: the transcript sits above the composer.
    let conversation = get("conversation");
    let composer = get("composer");
    assert!(
        composer.origin.y
            >= conversation.origin.y + conversation.size.height - px(2.),
        "the composer overlaps the transcript at {width}px: \
         conversation {conversation:?}, composer {composer:?}"
    );

    // The reading column is centred in the chat column at every width; when
    // the window is too narrow the panel fills the column instead of being
    // stretched past it.
    let column = get("chat-column");
    let panel = get("chat-panel");
    let column_centre = column.origin.x + column.size.width / 2.;
    let panel_centre = panel.origin.x + panel.size.width / 2.;
    assert!(
        (column_centre - panel_centre).abs() <= px(2.),
        "the reading column is not centred at {width}px: \
         column {column:?}, panel {panel:?}"
    );
    // The panel covers the whole chat area: as wide as the chat column at
    // every width.
    assert!(
        (panel.size.width - column.size.width).abs() <= px(1.),
        "the panel is not as wide as the chat column at {width}px: \
         column {column:?}, panel {panel:?}"
    );

    // The sidebar, when shown, stays inside the window and clear of the chat
    // column.
    if let Some(sidebar) = bounds.get("sidebar") {
        assert!(
            sidebar.origin.x >= px(0.)
                && sidebar.origin.y >= px(0.)
                && sidebar.origin.x + sidebar.size.width <= px(width)
                && sidebar.origin.y + sidebar.size.height <= px(H),
            "the sidebar is outside the {width}px window: {sidebar:?}"
        );
        assert!(
            sidebar.origin.x + sidebar.size.width <= column.origin.x + px(2.),
            "the sidebar overlaps the chat column at {width}px: \
             sidebar {sidebar:?}, column {column:?}"
        );
    }
}

#[gpui_kit::test]
async fn layout_at_600px_centres_the_column_and_keeps_the_composer_visible(
    cx: &mut TestAppContext,
) {
    reading_layout_holds_at_width(cx, 600.).await;
}

#[gpui_kit::test]
async fn layout_at_1000px_centres_the_column_and_keeps_the_composer_visible(
    cx: &mut TestAppContext,
) {
    reading_layout_holds_at_width(cx, 1000.).await;
}

#[gpui_kit::test]
async fn layout_at_1700px_centres_the_column_and_keeps_the_composer_visible(
    cx: &mut TestAppContext,
) {
    reading_layout_holds_at_width(cx, 1700.).await;
}

/// Piece 10 step 6b (Rustia, Juan 2026-12-24): the empty session shows one
/// centred block — the question line and the composer card, at most 1040 px
/// wide with 32 px of margin on each side of the chat column — inside the
/// chat column; the card sits centred within 1 px and fully inside the
/// window, and at 1364x900 with a 357 px sidebar the card is at least 900 px
/// wide. An idle empty session hides the footer.
#[gpui_kit::test]
async fn empty_session_centers_the_composer_card(cx: &mut TestAppContext) {
    // Window 1: 960x700 — the card stays at most 1040 px wide, centred in
    // the chat column, fully inside the window; an idle empty session hides
    // the footer.
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // Idle: without a client the status stays "connecting…", and
            // the footer-hide only applies to the initialized idle state.
            view.initialized = true;
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    {
        let bounds = capture.borrow();
        let composer = bounds
            .get("composer")
            .cloned()
            .expect("no composer bounds in the empty session");
        let column = bounds
            .get("chat-column")
            .cloned()
            .expect("no chat-column bounds");
        assert!(
            composer.size.width <= px(1040.),
            "the composer card is wider than 1040 px: {}",
            composer.size.width
        );
        let card_center = composer.origin.x + composer.size.width / 2.;
        let column_center = column.origin.x + column.size.width / 2.;
        assert!(
            (card_center - column_center).abs() <= px(1.),
            "the composer card is not centred in the chat column: card {composer:?}, \
             column {column:?}"
        );
        assert!(
            composer.origin.x >= px(0.)
                && composer.origin.y >= px(0.)
                && composer.origin.x + composer.size.width <= px(WIDTH)
                && composer.origin.y + composer.size.height <= px(HEIGHT),
            "the composer card is outside the window: {composer:?}"
        );
        assert!(
            !bounds.contains_key("footer"),
            "an idle empty session shows the footer: {:?}",
            bounds.get("footer")
        );
    }
    // Window 2: 1364x900 with a 357 px sidebar — the real window's room —
    // the card is at least 900 px wide.
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, 1364., 900., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.sidebar_width_pref = Some(357.);
            view.sidebar = true;
            view.initialized = true;
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let composer = bounds
        .get("composer")
        .cloned()
        .expect("no composer bounds in the wide empty session");
    assert!(
        composer.size.width >= px(900.),
        "at 1364x900 with a 357 px sidebar the composer card is narrower \
         than 900 px: {}",
        composer.size.width
    );
}

/// Piece 10 step 6b: the session with messages keeps the transcript and
/// puts the same composer card at the bottom of the column, below the
/// transcript, with the footer under it.
#[gpui_kit::test]
async fn one_item_puts_the_composer_at_the_bottom(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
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
    let composer = bounds
        .get("composer")
        .cloned()
        .expect("no composer bounds with one item");
    let conversation = bounds
        .get("conversation")
        .cloned()
        .expect("no conversation bounds with one item");
    assert!(
        composer.origin.y >= conversation.origin.y + conversation.size.height,
        "the composer card is not below the transcript: {composer:?} vs {conversation:?}"
    );
    let footer = bounds
        .get("footer")
        .cloned()
        .expect("no footer bounds with one item");
    assert!(
        footer.origin.y >= composer.origin.y + composer.size.height,
        "the footer is not below the composer card: {footer:?} vs {composer:?}"
    );
    assert!(
        composer.origin.x + composer.size.width <= px(WIDTH)
            && composer.origin.y + composer.size.height <= px(HEIGHT),
        "the composer card is outside the window: {composer:?}"
    );
}

/// Centred card task (Juan 2026-12-25): the hint centres in the text box
/// both ways in both cards — the start card joins the dock's centred
/// hint. At 1600 and at 560 px wide, in both cards, the middle of the
/// hint is within 2 px of the middle of the text box in both directions,
/// and a short typed text centres too.
#[gpui_kit::test]
async fn the_hint_and_a_short_text_are_centred_in_both_cards(cx: &mut TestAppContext) {
    for width in [1600., 560.] {
        // The start card: the empty session's card.
        let capture = probe();
        let cap = capture.clone();
        let (view, handle) = open_bare_view(cx, width, 900., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.initialized = true;
                view
            })
        })
        .await;
        // The hint shows while the box is empty and unfocused; the app
        // focuses the box at startup, so the root takes the focus here.
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx| {
                v.root_focus.focus(window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        // Frame 1: the hint draws over the empty box; the `text-box`
        // probe carries the width the centring reads.
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        assert_hint_centred(&capture, &format!("the start card at {width} px"));
        // A short typed text centres: frame 2 reads frame 1's box width.
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx| {
                v.textarea.update(cx, |t, cx| t.set_value("hola", window, cx));
            });
            window.render_frame(cx);
        })
        .unwrap();
        assert_typed_text_centred(cx, &handle, &capture, &format!("the start card at {width} px"));
        // The dock: the same rows in the session with messages' card.
        let capture = probe();
        let cap = capture.clone();
        let (_view, handle) = open_bare_view(cx, width, 900., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.initialized = true;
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
        // The root takes the focus from the box, as above: the hint shows
        // while the empty box is unfocused.
        cx.update_window(handle, |_, window, cx| {
            _view.update(cx, |v, cx| {
                v.root_focus.focus(window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        assert_hint_centred(&capture, &format!("the dock at {width} px"));
    }
}

/// The middle of the hint is within 2 px of the middle of the text box in
/// both directions.
fn assert_hint_centred(capture: &Probe, place: &str) {
    let bounds = capture.borrow();
    let Some(hint) = bounds.get("hint").cloned() else {
        panic!(
            "no hint bounds in {place}; captured: {:?}",
            bounds.keys().collect::<Vec<_>>()
        );
    };
    let text_box = bounds
        .get("text-box")
        .cloned()
        .expect("no text-box bounds");
    let hint_cx = hint.origin.x + hint.size.width / 2.;
    let hint_cy = hint.origin.y + hint.size.height / 2.;
    let box_cx = text_box.origin.x + text_box.size.width / 2.;
    let box_cy = text_box.origin.y + text_box.size.height / 2.;
    assert!(
        (hint_cx - box_cx).abs() <= px(2.) && (hint_cy - box_cy).abs() <= px(2.),
        "the hint is not centred in the text box in {place}: \
         hint {hint:?}, text box {text_box:?}"
    );
}

/// A short typed text centres: the textarea's left padding is half the
/// box minus the text, within 2 px. The text is shaped with the window's
/// text system as the composer shapes it.
fn assert_typed_text_centred(
    cx: &mut TestAppContext,
    handle: &gpui_kit::AnyWindowHandle,
    capture: &Probe,
    place: &str,
) {
    let (left, box_width, text_width) = cx
        .update_window(*handle, |_, window, _| {
            let left = capture
                .borrow()
                .get("textarea-left")
                .cloned()
                .expect("no textarea-left bounds")
                .origin
                .x;
            let box_width = capture
                .borrow()
                .get("text-box")
                .cloned()
                .expect("no text-box bounds")
                .size
                .width;
            let style = window.text_style();
            let run = gpui::TextRun {
                len: "hola".len(),
                font: style.font(),
                color: Hsla::transparent_black(),
                ..Default::default()
            };
            let text_width = window
                .text_system()
                .layout_line(
                    "hola",
                    style.font_size.to_pixels(window.rem_size()),
                    &[run],
                    None,
                )
                .width;
            (left, box_width, text_width)
        })
        .unwrap();
    let expected = px((f32::from(box_width) - f32::from(text_width)) / 2.);
    assert!(
        (left - expected).abs() <= px(2.),
        "the typed text is not centred in {place}: \
         left padding {left}, expected {expected} (box {box_width}, text {text_width})"
    );
}

/// Piece 10 step 6b: a 600x400 window keeps the composer card and the
/// Send button fully inside the window — the centred block's 16 px margins
/// hold in a narrow window.
#[gpui_kit::test]
async fn a_600x400_window_keeps_composer_and_send_inside(cx: &mut TestAppContext) {
    const W: f32 = 600.;
    const H: f32 = 400.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    for name in ["composer", "send"] {
        let b = bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"));
        assert!(
            b.origin.x >= px(0.)
                && b.origin.y >= px(0.)
                && b.origin.x + b.size.width <= px(W)
                && b.origin.y + b.size.height <= px(H),
            "`{name}` is outside the {W}x{H} window: {b:?}"
        );
    }
}

/// Piece 10 step 6b: the folder control always shows the folder name,
/// also for the default folder — no "Choose folder…" placeholder.
#[gpui_kit::test]
async fn the_folder_label_shows_the_default_folder_name(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let label_out: Rc<RefCell<Option<TextProbe>>> = Rc::new(RefCell::new(None));
    let out = label_out.clone();
    let (_view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            *out.borrow_mut() = Some(view.text_probe.clone());
            view
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let labels = label_out
        .borrow()
        .clone()
        .expect("the view was never built");
    let label = labels
        .borrow()
        .get("folder-label")
        .cloned()
        .expect("no folder label captured during paint");
    assert_eq!(
        label, "dsh-layout-test",
        "the folder control did not show the default folder's name"
    );
}

/// Model control recovery (Juan 2026-12-25): the control says which
/// action failed — a failed start draws "Could not start" and a failed
/// stop draws "Could not stop" (fault B: the failure used to hide the
/// real state and always say "Could not start"). The view carries the
/// failure and the model state directly — the test never runs the
/// scripts.
#[gpui_kit::test]
async fn the_model_control_says_which_action_failed(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let text_out: Rc<RefCell<Option<TextProbe>>> = Rc::new(RefCell::new(None));
    let out = text_out.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            *out.borrow_mut() = Some(view.text_probe.clone());
            view
        })
    })
    .await;
    let texts = text_out
        .borrow()
        .clone()
        .expect("the view was never built");

    // A failed start: the model stayed off, and the control says so.
    cx.update(|app| {
        view.update(app, |v, _| {
            v.model_action = Some(ModelAction::Failed {
                kind: FailedKind::Start,
                error: "port 8094 is already in use".into(),
                state: crate::title_status::ModelState::Off,
            });
            v.title_status = Some(crate::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: crate::title_status::ModelState::Off,
                separate: false,
            });
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(
        texts.borrow().get("model-label").map(String::as_str),
        Some("Could not start"),
        "a failed start must say \"Could not start\""
    );

    // A failed stop: the model is up — it came up from a terminal — and
    // the control says the stop failed, not the start.
    cx.update(|app| {
        view.update(app, |v, _| {
            v.model_action = Some(ModelAction::Failed {
                kind: FailedKind::Stop,
                error: "chao did not finish within 2 minutes".into(),
                state: crate::title_status::ModelState::Up {
                    model: "qwen4-35b-a3b-nvfp4".into(),
                    engine: "Rust engine".into(),
                    model_file: None,
                    cards: None,
                    context: None,
                },
            });
            if let Some(status) = &mut v.title_status {
                status.model = crate::title_status::ModelState::Up {
                    model: "qwen4-35b-a3b-nvfp4".into(),
                    engine: "Rust engine".into(),
                    model_file: None,
                    cards: None,
                    context: None,
                };
            }
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(
        texts.borrow().get("model-label").map(String::as_str),
        Some("Could not stop"),
        "a failed stop must say \"Could not stop\", never \"Could not start\""
    );
}

/// The model menu lines task (Juan 2027-01-01): with a list of two models
/// and Swift up, the menu offers "Change to Libre"; a click on it calls
/// the change — seen through the fake scripts and the model file: the
/// change stops what is mounted (`chao`), writes the chosen path to the
/// model file and starts. The scripts are the fakes of the agents change,
/// pointed at by the home override — no real script ever runs.
#[gpui_kit::test]
async fn the_menu_click_on_change_to_libre_mounts_the_model(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let _lock = AgentsHomeLock::acquire();
    // The fake home: the scripts, the list and the model files — no real
    // one runs and no real config is read or written.
    let dir = std::env::temp_dir().join(format!(
        "dsh-rs-model-menu-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(dir.join("bin")).expect("the fake bin");
    std::fs::create_dir_all(dir.join("tools")).expect("the fake tools");
    std::fs::create_dir_all(dir.join("models")).expect("the models folder");
    std::fs::create_dir_all(dir.join(".config/dsh-rs")).expect("the config folder");
    let order = dir.join("order");
    let model = dir.join(".config/dsh-rs/model");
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
    std::os::unix::fs::symlink(
        dir.join("tools/manifiestate_rust"),
        dir.join("bin/manifiestate_rust"),
    )
    .expect("the fake link is made");
    let swift = dir.join("models/Swift-35B.gguf");
    let libre = dir.join("models/mistral-uncensored-7b.gguf");
    std::fs::write(&swift, b"x").expect("the Swift model file");
    std::fs::write(&libre, b"x").expect("the Libre model file");
    std::fs::write(
        dir.join(".config/dsh-rs/models"),
        format!("{}\n{}\n", swift.display(), libre.display()),
    )
    .expect("the list file");
    let _home = crate::model_control::HomeOverride::set(&dir);

    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    // Swift up, its file the one the list shows — the loaded model keeps
    // its name, the other offers "Change to NAME".
    cx.update(|app| {
        view.update(app, |v, _| {
            v.title_status = Some(crate::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: crate::title_status::ModelState::Up {
                    model: "Swift-35B".into(),
                    engine: "Rust engine".into(),
                    model_file: Some("Swift-35B.gguf".into()),
                    cards: None,
                    context: None,
                },
                separate: false,
            });
        })
    });

    // Open the menu: the trigger click, then the parked frames until the
    // line shows — the menu draws in a deferred layer, like the row menu.
    cx.update_window(handle, |_, window, cx| {
        window.click("model-control", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        assert!(
            window.try_find_by_label("Change to Libre").is_some(),
            "the menu must offer \"Change to Libre\""
        );
        // The menu's order: the loaded model keeps its name (0), then
        // "Change to Libre" (1), then "Stop the model" (2) — the click
        // lands on the line of the change.
        window.click(1usize, cx);
    })
    .unwrap();

    // The change: the stop first, then the model file carries the chosen
    // path — the click called the change, seen through the files.
    pump_view_until(cx, &view, "the menu change", |v| {
        let _ = v;
        std::fs::read_to_string(&order).is_ok_and(|f| f.lines().count() >= 2)
    });
    let lines: Vec<String> = std::fs::read_to_string(&order)
        .expect("the order file")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines[0], "chao",
        "the click must stop what is mounted first"
    );
    assert_eq!(
        std::fs::read_to_string(&model).expect("the model file"),
        format!("{}\n", libre.display()),
        "the click must write the chosen model to the model file"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `user/message` event of kind "user" — the shape the engine logs for a
/// prompt and for a join the running turn took (`drain_steering`).
fn user_message_event(text: &str, seq: u64) -> serde_json::Value {
    serde_json::json!({
        "type": "user/message",
        "seq": seq,
        "time": "2026-12-26T00:00:00Z",
        "data": {
            "content": [{"type": "text", "text": text}],
            "source": {"kind": "user"},
            "role": "user",
        }
    })
}

/// A `turn/end` event: the turn finished; texts still joining go to the
/// front of the queue.
fn turn_end_event(seq: u64) -> serde_json::Value {
    serde_json::json!({
        "type": "turn/end",
        "seq": seq,
        "time": "2026-12-26T00:00:00Z",
        "data": { "turn": 1, "reason": {"kind": "completed"} }
    })
}

/// Waits until the fake server's frame log (`path`) carries `needle`,
/// returning its content; panics after 5 s. The record is the wire truth.
fn wait_record_contains(path: &std::path::Path, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "the record never carried {needle}: {text}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Piece 10 step 7 rule 1: messages typed while the session runs wait in the
/// queue in order; each idle sends the next one, head first.
#[gpui_kit::test]
async fn messages_typed_while_running_wait_in_order_and_go_out_on_idle(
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

    // The first message goes out (no wire: dispatch marks the session
    // running); the next two wait in the queue, in order.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.send("first", window, cx);
            v.send("second", window, cx);
            v.send("third", window, cx);
        });
    })
    .unwrap();

    let active =
        cx.update(|app| view.update(app, |v, _| v.active.clone().expect("an active session")));
    let (running, queue) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.sessions.get(&active).expect("the chat");
            (chat.running, chat.queue.clone())
        })
    });
    assert!(
        running,
        "the first message did not put the session in flight"
    );
    assert_eq!(
        queue,
        vec!["second".to_string(), "third".to_string()],
        "the messages typed while running did not wait in order"
    );

    // First idle: the head of the queue ("second") goes out.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(status_notification(&active, "idle"), cx);
        })
    });
    let (running, queue) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.sessions.get(&active).expect("the chat");
            (chat.running, chat.queue.clone())
        })
    });
    assert!(
        running,
        "the first idle did not send the next queued message"
    );
    assert_eq!(
        queue,
        vec!["third".to_string()],
        "the first idle did not send the head of the queue"
    );

    // Second idle: "third" goes out; the queue empties.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(status_notification(&active, "idle"), cx);
        })
    });
    let queue = cx.update(|app| {
        view.update(app, |v, _| {
            v.sessions.get(&active).expect("the chat").queue.clone()
        })
    });
    assert!(
        queue.is_empty(),
        "the second idle did not empty the queue: {queue:?}"
    );
}

/// Piece 10 step 7 rule 2: an idle older than the prompt just sent (a
/// `prompt_id` still set) dispatches nothing; the queue keeps waiting.
#[gpui_kit::test]
async fn a_stale_idle_never_dispatches_while_a_prompt_is_in_flight(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            view
        })
    })
    .await;

    let active = cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("an active session");
            // A prompt is in flight and one message waits for it.
            let chat = v.sessions.get_mut(&id).expect("the chat");
            chat.queue.push("waited".to_string());
            chat.prompt_id = Some(7);
            chat.running = false;
            id
        })
    });

    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(status_notification(&active, "idle"), cx);
        })
    });

    let queue = cx.update(|app| {
        view.update(app, |v, _| {
            v.sessions.get(&active).expect("the chat").queue.clone()
        })
    });
    assert_eq!(
        queue,
        vec!["waited".to_string()],
        "the stale idle dispatched the queue even though a prompt is in flight"
    );
}

/// Piece 10 step 7 rules 3 and 6: Stop returns the queue and the half-written
/// draft to the composer and the next idle sends nothing. This is the method
/// the Stop button's action invokes, so it also proves the window reaches
/// `return_queue_to_draft`.
#[gpui_kit::test]
async fn stop_puts_the_queue_and_the_draft_back_in_the_composer(cx: &mut TestAppContext) {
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

    // A message is in flight, one waits in the queue, and the composer holds
    // a half-written draft.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.send("in-flight", window, cx);
            v.send("queued", window, cx);
            v.textarea
                .update(cx, |t, cx| t.set_value("half-written", window, cx));
        });
    })
    .unwrap();

    // Stop through the real path the button takes.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| v.stop(window, cx));
    })
    .unwrap();

    let active =
        cx.update(|app| view.update(app, |v, _| v.active.clone().expect("an active session")));
    let (queue, draft) = cx.update(|app| {
        view.update(app, |v, cx| {
            let queue = v.sessions.get(&active).expect("the chat").queue.clone();
            let draft = v.textarea.update(cx, |t, _| t.value().to_string());
            (queue, draft)
        })
    });
    assert!(queue.is_empty(), "Stop did not empty the queue: {queue:?}");
    assert_eq!(
        draft, "queued\n\nhalf-written",
        "Stop did not return the queue and the draft to the composer"
    );

    // The next idle sends nothing: the queue is empty.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(status_notification(&active, "idle"), cx);
        })
    });
    let draft = cx.update(|app| {
        view.update(app, |v, cx| v.textarea.update(cx, |t, _| t.value().to_string()))
    });
    assert_eq!(
        draft, "queued\n\nhalf-written",
        "the idle after Stop changed the composer"
    );
}

/// Piece 10 step 7 rule 3: a failed turn returns the queue to the composer
/// instead of dispatching it.
#[gpui_kit::test]
async fn a_failed_turn_returns_the_queue_to_the_composer(cx: &mut TestAppContext) {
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

    let active = cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("an active session");
            let chat = v.sessions.get_mut(&id).expect("the chat");
            chat.queue.push("remember me".to_string());
            chat.state.last_turn_failed = true;
            id
        })
    });
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea
                .update(cx, |t, cx| t.set_value("and this", window, cx));
        });
    })
    .unwrap();

    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(status_notification(&active, "idle"), cx);
        })
    });

    let (queue, draft) = cx.update(|app| {
        view.update(app, |v, cx| {
            let queue = v.sessions.get(&active).expect("the chat").queue.clone();
            let draft = v.textarea.update(cx, |t, _| t.value().to_string());
            (queue, draft)
        })
    });
    assert!(
        queue.is_empty(),
        "the failed turn left the queue in place: {queue:?}"
    );
    assert_eq!(
        draft, "remember me\n\nand this",
        "the failed turn did not return the queue to the composer"
    );
}

/// Piece 10 step 7 rule 6: "Send now" on a queue row moves it to the front
/// (the next one out); the rest of the queue stays put.
#[gpui_kit::test]
async fn send_now_moves_a_row_to_the_front_and_keeps_the_rest(cx: &mut TestAppContext) {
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

    let active = cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            // Put the session in flight so the sends queue.
            v.on_server_msg(status_notification(&id, "running"), cx);
            id
        })
    });
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            for text in ["a", "b", "c"] {
                v.send(text, window, cx);
            }
        });
    })
    .unwrap();

    let before = cx.update(|app| {
        view.update(app, |v, _| {
            v.sessions.get(&active).expect("the chat").queue.clone()
        })
    });
    assert_eq!(
        before,
        vec!["a".to_string(), "b".to_string(), "c".to_string()],
        "the setup did not queue three messages"
    );

    cx.update(|app| {
        view.update(app, |v, cx| v.send_now(1, cx));
    });

    let after = cx.update(|app| {
        view.update(app, |v, _| {
            v.sessions.get(&active).expect("the chat").queue.clone()
        })
    });
    assert_eq!(
        after,
        vec!["b".to_string(), "a".to_string(), "c".to_string()],
        "Send now did not move the row to the front and keep the rest"
    );
}

/// 2026-12-26 design task STEP 4: "Send now" stands at the left of Stop
/// while a turn runs AND the composer has text. With an empty box it is not
/// there; it appears and goes away as the box fills and empties. Enter still
/// only queues (it never interrupts), Stop still returns the queue to the
/// composer, and the returned text brings the button back.
#[gpui_kit::test]
async fn send_now_button_tracks_the_box_while_a_turn_runs(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            // The dock only exists in a session with messages.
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

    // The turn runs; the box is empty: "Send now" is not there.
    let active = cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            v.on_server_msg(status_notification(&id, "running"), cx);
            id
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let found_empty = cx
        .update_window(handle, |_, window, _| window.try_find("send-now").is_some())
        .unwrap();
    assert!(
        !found_empty,
        "\"Send now\" stood next to Stop with an empty box"
    );

    // The user types: it appears, 32 px tall, at the left of Stop, 8 px apart.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea
                .update(cx, |t, cx| t.set_value("hello", window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();
    let (now_b, stop_b) = cx
        .update_window(handle, |_, window, _| {
            (
                window.find("send-now").bounds(),
                window.find("send").bounds(),
            )
        })
        .unwrap();
    assert!(
        (f32::from(now_b.size.height) - 32.).abs() <= 1.,
        "\"Send now\" is not 32 px tall: {now_b:?}"
    );
    let gap = f32::from(stop_b.origin.x)
        - (f32::from(now_b.origin.x) + f32::from(now_b.size.width));
    assert!(
        (gap - 8.).abs() <= 1.,
        "\"Send now\" does not stand 8 px at the left of Stop: gap {gap}, {now_b:?} vs {stop_b:?}"
    );

    // Enter still only queues: the text waits in the queue, the box cleans,
    // and with the empty box the button goes away.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.send("hello", window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    let queue = cx.update(|app| {
        view.update(app, |v, _| {
            v.sessions.get(&active).expect("the chat").queue.clone()
        })
    });
    assert_eq!(
        queue,
        vec!["hello".to_string()],
        "Enter while running did not queue the text"
    );
    let found_after_enter = cx
        .update_window(handle, |_, window, _| window.try_find("send-now").is_some())
        .unwrap();
    assert!(
        !found_after_enter,
        "\"Send now\" stayed after Enter cleaned the box"
    );

    // Stop still works: the queue returns to the composer, and with the
    // returned text the button is back.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.stop(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    let draft = cx.update(|app| {
        view.update(app, |v, cx| {
            v.textarea.update(cx, |t, _| t.value().to_string())
        })
    });
    assert_eq!(
        draft, "hello",
        "Stop did not return the queue to the composer"
    );
    let found_after_stop = cx
        .update_window(handle, |_, window, _| window.try_find("send-now").is_some())
        .unwrap();
    assert!(
        found_after_stop,
        "\"Send now\" did not come back with the text Stop returned"
    );
}

/// The 2026-12-26 task: opens a wire view on the fake server whose first
/// turn stays open (`idle_after_prompt` false) and sends "first", returning
/// the view, its window handle and the frame log's path. By the time it
/// returns the prompt is acked (`prompt_id` cleared) and the turn runs.
async fn open_steer_view(
    cx: &mut TestAppContext,
    tag: &str,
) -> (Entity<ChatView>, gpui_kit::AnyWindowHandle, std::path::PathBuf) {
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-send-now-{tag}-{}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&rec);
    let client = spawn_fake_sidebar_server(rec.display().to_string().as_str(), None, false);
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, Some(client), CWD.into(), cap.clone()))
    })
    .await;
    // send() waits for initialize.
    pump_view_until(cx, &view, "the initialize answer", |v| v.initialized);
    // The first message goes out; the turn stays open (no idle follows).
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.send("first", window, cx);
        });
    })
    .unwrap();
    wait_record_contains(&rec, "\"text\":\"first\"");
    // The prompt's ack clears the prompt_id, so a later idle dispatches.
    pump_view_until(cx, &view, "the first prompt's ack", |v| {
        v.active_chat().is_some_and(|c| c.prompt_id.is_none())
    });
    (view, handle, rec)
}

/// The 2026-12-26 task over the wire — it replaces the old "Send now
/// interrupts" test. The click notes the queue length, calls the same `send`
/// Enter calls (the text queues while the turn runs), and only because the
/// queue grew by one calls `send_now`: the text leaves for the session's
/// `joining` list and goes out as ONE `session/steer` — the turn is NOT
/// interrupted. The `user/message` event the running turn logs for the join
/// makes the joining row go away; the event draws the bubble, as today.
#[gpui_kit::test]
async fn send_now_click_joins_the_turn_with_one_steer_and_no_interrupt(
    cx: &mut TestAppContext,
) {
    let (view, handle, rec) = open_steer_view(cx, "steer").await;
    let running = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat().is_some_and(|c| c.running)
        })
    });
    assert!(running, "the first turn did not stay running");

    // With the empty box "Send now" is not there; the user types, it appears.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let found_empty = cx
        .update_window(handle, |_, window, _| window.try_find("send-now").is_some())
        .unwrap();
    assert!(
        !found_empty,
        "\"Send now\" stood next to Stop with an empty box"
    );
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea
                .update(cx, |t, cx| t.set_value("now please", window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();
    let found_typed = cx
        .update_window(handle, |_, window, _| window.try_find("send-now").is_some())
        .unwrap();
    assert!(
        found_typed,
        "\"Send now\" did not appear with text while the turn runs"
    );

    // The click: the box's text queues, the queue grew by one, so `send_now`
    // joins it — one `session/steer`, no interrupt. The text leaves the box
    // for the `joining` list.
    cx.update_window(handle, |_, window, cx| {
        window.click("send-now", cx);
    })
    .unwrap();
    let (queue, joining, box_text) = cx.update(|app| {
        view.update(app, |v, cx| {
            let queue = v.active_chat().expect("the active chat").queue.clone();
            let joining = v.active_chat().expect("the active chat").joining.clone();
            let box_text = v.textarea.update(cx, |t, _| t.value().to_string());
            (queue, joining, box_text)
        })
    });
    assert!(
        queue.is_empty(),
        "the click left the text in the queue: {queue:?}"
    );
    assert_eq!(
        joining,
        vec!["now please".to_string()],
        "the click did not move the text to joining"
    );
    assert_eq!(box_text, "", "the click did not empty the box");

    // Exactly one `session/steer` reaches the server, carrying the text, and
    // no `session/interrupt` ever does.
    let frames = wait_record_contains(&rec, "session/steer");
    assert_eq!(
        frames.matches("session/steer").count(),
        1,
        "the click sent more than one steer: {frames}"
    );
    assert!(
        frames.contains("\"text\":\"now please\""),
        "the steer did not carry the text: {frames}"
    );
    assert_eq!(
        frames.matches("session/interrupt").count(),
        0,
        "Send now interrupted the turn: {frames}"
    );

    // The running turn logs the join as a `user/message` of kind "user": the
    // joining row goes away — the event draws the bubble, as today.
    let active = cx.update(|app| {
        view.update(app, |v, _| v.active.clone().expect("an active session"))
    });
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(
                event_notification(&active, user_message_event("now please", 3)),
                cx,
            );
        })
    });
    let joining_after = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat().expect("the chat").joining.clone()
        })
    });
    assert!(
        joining_after.is_empty(),
        "the user/message event did not take the joining row: {joining_after:?}"
    );

    leak_client(cx, &view);
}

/// The 2026-12-26 task: the turn ends while a text still joins — the engine
/// never took it. The `turn/end` moves it to the front of the queue and the
/// next idle sends it as a normal prompt, exactly once.
#[gpui_kit::test]
async fn send_now_text_leaves_as_the_next_prompt_when_the_turn_ends_first(
    cx: &mut TestAppContext,
) {
    let (view, handle, rec) = open_steer_view(cx, "ends").await;

    // The user types and clicks "Send now": the text joins the running turn.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea
                .update(cx, |t, cx| t.set_value("join me", window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.click("send-now", cx);
    })
    .unwrap();
    let joining = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat().expect("the chat").joining.clone()
        })
    });
    assert_eq!(
        joining,
        vec!["join me".to_string()],
        "the click did not join the text"
    );
    wait_record_contains(&rec, "session/steer");

    // The turn ends with the text still joining: it moves to the front of the
    // queue, in order.
    let active = cx.update(|app| {
        view.update(app, |v, _| v.active.clone().expect("an active session"))
    });
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(event_notification(&active, turn_end_event(4)), cx);
        })
    });
    let (queue, joining_after) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.active_chat().expect("the chat");
            (chat.queue.clone(), chat.joining.clone())
        })
    });
    assert_eq!(
        queue,
        vec!["join me".to_string()],
        "the turn end did not move the joining text to the queue front"
    );
    assert!(
        joining_after.is_empty(),
        "the turn end left the text joining: {joining_after:?}"
    );

    // The next idle sends it as a normal prompt — exactly once.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            v.on_server_msg(status_notification(&id, "idle"), cx);
        })
    });
    // Wait for the join to leave as a prompt: the needle must name the
    // prompt line, not the steer frame, which carries the same text.
    let frames = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let text = std::fs::read_to_string(&rec).unwrap_or_default();
            let sent = text.lines().any(|line| {
                line.contains("session/prompt") && line.contains("join me")
            });
            if sent {
                break text;
            }
            assert!(
                Instant::now() < deadline,
                "the joining text never left as a prompt: {text}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let prompts = frames
        .lines()
        .filter(|line| line.contains("session/prompt") && line.contains("join me"))
        .count();
    assert_eq!(
        prompts, 1,
        "the joining text left as a prompt more than once: {frames}"
    );
    assert_eq!(
        frames.matches("session/interrupt").count(),
        0,
        "the turn ending sent an interrupt: {frames}"
    );

    leak_client(cx, &view);
}

/// The 2026-12-26 task: Stop cuts. A text still joining goes back to the
/// text box with the queue, in order.
#[gpui_kit::test]
async fn stop_returns_a_joining_text_to_the_box_with_the_queue(cx: &mut TestAppContext) {
    let (view, handle, _rec) = open_steer_view(cx, "stop").await;

    // The user types and clicks "Send now": the text joins the running turn.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea
                .update(cx, |t, cx| t.set_value("join me", window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.click("send-now", cx);
    })
    .unwrap();
    let joining = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat().expect("the chat").joining.clone()
        })
    });
    assert_eq!(
        joining,
        vec!["join me".to_string()],
        "the click did not join the text"
    );

    // Stop: the joining text goes back to the text box with the queue.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.stop(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    let draft = cx.update(|app| {
        view.update(app, |v, cx| {
            v.textarea.update(cx, |t, _| t.value().to_string())
        })
    });
    assert_eq!(
        draft, "join me",
        "Stop did not return the joining text to the box"
    );
    let queue = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat().expect("the chat").queue.clone()
        })
    });
    assert!(queue.is_empty(), "Stop left the queue behind: {queue:?}");
    let joining_after = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat().expect("the chat").joining.clone()
        })
    });
    assert!(
        joining_after.is_empty(),
        "Stop left the text joining: {joining_after:?}"
    );

    leak_client(cx, &view);
}

/// 2026-12-26 design task STEP 4: with "Send now" standing next to Stop,
/// the composer and both buttons stay inside a 600x400 window.
#[gpui_kit::test]
async fn send_now_and_stop_stay_inside_a_600x400_window(cx: &mut TestAppContext) {
    const W: f32 = 600.;
    const H: f32 = 400.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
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
    cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            v.on_server_msg(status_notification(&id, "running"), cx);
        })
    });
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea
                .update(cx, |t, cx| t.set_value("hello", window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();
    let composer = {
        let bounds = capture.borrow();
        bounds
            .get("composer")
            .cloned()
            .expect("no bounds captured for `composer`")
    };
    let (now_b, stop_b) = cx
        .update_window(handle, |_, window, _| {
            (
                window.find("send-now").bounds(),
                window.find("send").bounds(),
            )
        })
        .unwrap();
    for (name, b) in [
        ("composer", composer),
        ("send-now", now_b),
        ("send", stop_b),
    ] {
        assert!(
            b.origin.x >= px(0.)
                && b.origin.y >= px(0.)
                && b.origin.x + b.size.width <= px(W)
                && b.origin.y + b.size.height <= px(H),
            "`{name}` is outside the {W}x{H} window: {b:?}"
        );
    }
}

/// Piece 10 step 7 rule 7: "x" on a queue row removes only that row.
#[gpui_kit::test]
async fn the_x_removes_only_its_row(cx: &mut TestAppContext) {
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

    let active = cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            v.on_server_msg(status_notification(&id, "running"), cx);
            id
        })
    });
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            for text in ["a", "b", "c"] {
                v.send(text, window, cx);
            }
        });
    })
    .unwrap();

    cx.update(|app| {
        view.update(app, |v, cx| v.drop_queued(1, cx));
    });

    let after = cx.update(|app| {
        view.update(app, |v, _| {
            v.sessions.get(&active).expect("the chat").queue.clone()
        })
    });
    assert_eq!(
        after,
        vec!["a".to_string(), "c".to_string()],
        "the x removed the wrong row"
    );
}

/// Piece 10 step 7 rule 2: a session that is not on screen sends its queue on
/// its own idle; the session on screen keeps its draft.
#[gpui_kit::test]
async fn a_hidden_sessions_queue_goes_out_on_its_own_idle(cx: &mut TestAppContext) {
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

    cx.update(|app| {
        view.update(app, |v, _| {
            // B appears the way a notification for an unknown session does.
            v.ensure_session("session-b");
            let b = v.sessions.get_mut("session-b").expect("session-b");
            b.running = true;
            b.queue.push("hidden msg".to_string());
        });
    });
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea
                .update(cx, |t, cx| t.set_value("on-screen draft", window, cx));
        });
    })
    .unwrap();

    // The hidden session's own idle sends its queue.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(status_notification("session-b", "idle"), cx);
        })
    });

    let (b_queue, b_running, a_draft) = cx.update(|app| {
        view.update(app, |v, cx| {
            let b = v.sessions.get("session-b").expect("session-b");
            let b_queue = b.queue.clone();
            let b_running = b.running;
            let a_draft = v.textarea.update(cx, |t, _| t.value().to_string());
            (b_queue, b_running, a_draft)
        })
    });
    assert!(
        b_queue.is_empty(),
        "the hidden session's queue did not go out: {b_queue:?}"
    );
    assert!(
        b_running,
        "the hidden session did not go running after its idle sent the queue"
    );
    assert_eq!(
        a_draft, "on-screen draft",
        "the hidden session's idle touched the session on screen"
    );
}

/// Piece 10 step 7 rules 1 and 2 over the wire: messages typed while a turn
/// runs wait in the queue and each idle sends the next one; every message
/// reaches the server exactly once, in order.
#[gpui_kit::test]
async fn queued_messages_go_out_in_order_one_prompt_each(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-queue-{}-order.txt",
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

    // send() waits for initialize.
    pump_view_until(cx, &view, "the initialize answer", |v| v.initialized);

    // The first message goes out; the next two wait. All three sends happen
    // before any answer is pumped, so the session is still running when the
    // second and third are typed.
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.send("msg-one", window, cx);
            v.send("msg-two", window, cx);
            v.send("msg-three", window, cx);
        });
    })
    .unwrap();

    // Each idle sends the next queued message until the queue empties and the
    // last turn ends.
    pump_view_until(cx, &view, "the queue to drain", |v| {
        v.active_chat()
            .is_some_and(|c| c.queue.is_empty() && !c.running)
    });

    let frames = std::fs::read_to_string(&rec).expect("the record file");
    let pos = |m: &str| {
        frames
            .find(m)
            .unwrap_or_else(|| panic!("no {m} frame reached the server"))
    };
    assert_eq!(
        frames.matches("session/prompt").count(),
        3,
        "the three messages did not go out as three prompts: {frames}"
    );
    let (one, two, three) = (
        pos("\"text\":\"msg-one\""),
        pos("\"text\":\"msg-two\""),
        pos("\"text\":\"msg-three\""),
    );
    assert!(
        one < two && two < three,
        "the queued messages did not go out in order: one={one} two={two} three={three}"
    );
    for text in ["msg-one", "msg-two", "msg-three"] {
        assert_eq!(
            frames.matches(&format!("\"text\":\"{text}\"")).count(),
            1,
            "the message {text} went out more than once: {frames}"
        );
    }

    leak_client(cx, &view);
}

/// Piece 10 step 7: a 600x400 window with six messages waiting keeps the
/// composer, the Send button, the queue card and the footer fully inside the
/// window, stacked without overlap. The card stays three rows high — the
/// rest of the queue scrolls inside it — and every one of the six rows is
/// built, counted through the text probe each row writes during paint.
#[gpui_kit::test]
async fn six_queued_messages_fit_in_a_600x400_window(cx: &mut TestAppContext) {
    const W: f32 = 600.;
    const H: f32 = 400.;
    let capture = probe();
    let cap = capture.clone();
    let text_out: Rc<RefCell<Option<TextProbe>>> = Rc::new(RefCell::new(None));
    let out = text_out.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            *out.borrow_mut() = Some(view.text_probe.clone());
            view
        })
    })
    .await;

    // Put the session in flight (the footer shows while it runs) and queue six
    // messages; the card shows three rows and the rest scrolls inside it.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            v.on_server_msg(status_notification(&id, "running"), cx);
        })
    });
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            for text in ["q1", "q2", "q3", "q4", "q5", "q6"] {
                v.send(text, window, cx);
            }
        });
    })
    .unwrap();

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    let bounds = capture.borrow();
    for name in ["composer", "send", "queue", "footer"] {
        let b = bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}`"));
        assert!(
            b.origin.x >= px(0.)
                && b.origin.y >= px(0.)
                && b.origin.x + b.size.width <= px(W)
                && b.origin.y + b.size.height <= px(H),
            "`{name}` is outside the {W}x{H} window: {b:?}"
        );
    }
    let composer = bounds.get("composer").cloned().expect("composer");
    let queue = bounds.get("queue").cloned().expect("queue");
    let footer = bounds.get("footer").cloned().expect("footer");
    assert!(
        queue.origin.y + queue.size.height <= composer.origin.y,
        "the queue card overlaps the composer: {queue:?} vs {composer:?}"
    );
    // Narrow composer (task): in this 600 px window the row is too narrow
    // to hold the fixed width built with "+ Attach", so the chip draws as
    // only "+" — the tooltip still carries the word Attach.
    // With the chip narrow the controls row stays on one line: the composer
    // no longer grows a control row taller over the footer, and the check
    // below allows no overlap at all.
    assert!(
        composer.origin.y + composer.size.height <= footer.origin.y + px(0.),
        "the footer overlaps the composer: {footer:?} vs {composer:?}"
    );

    // All six rows are built: each row writes its preview text to the text
    // probe during paint, rows scrolled out of view included, and the index
    // in the key is the real queue index.
    let texts = text_out
        .borrow()
        .clone()
        .expect("the view was never built");
    let mut row_indices: Vec<usize> = texts
        .borrow()
        .keys()
        .filter_map(|key| key.strip_prefix("queue-row-").and_then(|ix| ix.parse().ok()))
        .collect();
    row_indices.sort_unstable();
    assert_eq!(
        row_indices,
        (0..6).collect::<Vec<usize>>(),
        "the card did not build every queued row: {row_indices:?}"
    );
    for (index, text) in ["q1", "q2", "q3", "q4", "q5", "q6"].into_iter().enumerate() {
        assert_eq!(
            texts.borrow().get(&format!("queue-row-{index}")).map(String::as_str),
            Some(text),
            "queue row {index} does not hold the queued text"
        );
    }

    // The card stays three rows high: the measured row height times three,
    // plus the two hairline borders the card draws around the scroll region.
    let row0 = bounds
        .get("queue-row-0")
        .cloned()
        .expect("no row bounds captured");
    assert!(
        queue.size.height <= row0.size.height * 3. + px(2.),
        "the queue card grew past three rows: {queue:?} vs row {row0:?}"
    );
    assert!(
        queue.size.height >= row0.size.height * 3.,
        "the queue card shows fewer than three rows: {queue:?} vs row {row0:?}"
    );
}

/// The 2026-12-21 audit: two tasks that said "Repo: ~/biblioteca" were sent
/// from a session whose folder was ~/dsh-rs. When the text to send contains
/// "Repo: <path>" and that path (with ~ expanded) is neither the session
/// folder nor inside it, the first Send does not send: it shows one muted
/// line above the composer. A second Send with the same text sends it;
/// editing the text clears the warning.
#[gpui_kit::test]
async fn a_task_naming_another_repo_warns_before_it_sends(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let slot: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
    let s = slot.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        let v = cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()));
        *s.borrow_mut() = Some(v.clone());
        v
    })
    .await;

    // The view is initialized and the session has its folder, so Send runs.
    cx.update(|app| {
        view.update(app, |v, _| {
            v.initialized = true;
            let id = v.active.clone().expect("the first session");
            v.sessions.get_mut(&id).expect("the session").folder =
                Some(CWD.into());
        })
    });

    let task = "Do the work.\nRepo: /tmp/other-repo\n";
    let warning = format!(
        "This task names /tmp/other-repo but this session's folder is {CWD}. Press Send again to send it anyway."
    );

    // The first Send: blocked with the warning; nothing goes out.
    send_in_window(cx, handle, &slot, task);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let (stored, running, draft, painted) = cx.update(|app| {
        view.update(app, |v, cx| {
            let chat = v.active_chat().expect("the session");
            let draft = v.textarea.update(cx, |t, _| t.value().to_string());
            (
                chat.repo_warning.clone(),
                chat.running,
                draft,
                v.text_probe.borrow().get("repo-warning").cloned(),
            )
        })
    });
    assert_eq!(
        stored.as_deref(),
        Some(warning.as_str()),
        "the first Send did not warn"
    );
    assert!(!running, "the first Send went out");
    assert_eq!(draft, task, "the blocked Send cleaned the textarea");
    assert_eq!(
        painted.as_deref(),
        Some(warning.as_str()),
        "the warning is not painted above the composer"
    );

    // Editing the text clears the warning: one typed character is an edit.
    cx.update_window(handle, |_, window, cx| {
        let view = slot
            .borrow()
            .as_ref()
            .expect("the view was never built")
            .clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.insert("!", window, cx));
        });
    })
    .unwrap();
    let stored = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat()
                .expect("the session")
                .repo_warning
                .clone()
        })
    });
    assert_eq!(stored, None, "editing the text did not clear the warning");

    // The same mismatching text again: the warning stands, still not sent.
    send_in_window(cx, handle, &slot, task);
    let (stored, running) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.active_chat().expect("the session");
            (chat.repo_warning.clone(), chat.running)
        })
    });
    assert_eq!(
        stored.as_deref(),
        Some(warning.as_str()),
        "the re-typed mismatch did not warn again"
    );
    assert!(!running, "the re-typed mismatch went out");

    // The second Send with the same text: it goes through.
    cx.update_window(handle, |_, window, cx| {
        let view = slot
            .borrow()
            .as_ref()
            .expect("the view was never built")
            .clone();
        view.update(cx, |v, cx| {
            v.send(task, window, cx);
        });
    })
    .unwrap();
    let (stored, running, draft) = cx.update(|app| {
        view.update(app, |v, cx| {
            let chat = v.active_chat().expect("the session");
            let draft = v.textarea.update(cx, |t, _| t.value().to_string());
            (chat.repo_warning.clone(), chat.running, draft)
        })
    });
    assert_eq!(stored, None, "the second Send warned again");
    assert!(running, "the second Send did not send");
    assert_eq!(draft, "", "the sent text stayed in the textarea");

    // The 2026-12-22 audit: a repo INSIDE the session folder is another
    // folder — the session folder is not inside it — so the warning stands.
    // (The old code stayed silent here.) Back to idle for one more Send.
    cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("the session");
            v.sessions
                .get_mut(&id)
                .expect("the session")
                .running = false;
        })
    });
    let inside = "Do the work.\nRepo: /tmp/dsh-layout-test/sub\n";
    send_in_window(cx, handle, &slot, inside);
    let (stored, running) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.active_chat().expect("the session");
            (chat.repo_warning.clone(), chat.running)
        })
    });
    assert_eq!(
        stored.as_deref(),
        Some(
            format!(
                "This task names /tmp/dsh-layout-test/sub but this session's folder is {CWD}. Press Send again to send it anyway."
            )
            .as_str()
        ),
        "a repo inside the session folder did not warn"
    );
    assert!(!running, "a task inside the session folder went out");

    // The session folder inside the named folder stays silent and sends.
    cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("the session");
            v.sessions
                .get_mut(&id)
                .expect("the session")
                .running = false;
        })
    });
    let parent = "Do the work.\nRepo: /tmp\n";
    send_in_window(cx, handle, &slot, parent);
    let (stored, running) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.active_chat().expect("the session");
            (chat.repo_warning.clone(), chat.running)
        })
    });
    assert_eq!(stored, None, "the session's own parent folder warned");
    assert!(running, "a task in the session folder's parent did not send");

    // Real case 1 of the 2026-12-22 audit: the path ends at the first
    // comma, so "Repo: <folder>, branch main, HEAD x" from a session in
    // <folder> names its own folder and sends without a word.
    cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("the session");
            v.sessions
                .get_mut(&id)
                .expect("the session")
                .running = false;
        })
    });
    let own_comma =
        format!("Do the work.\nRepo: {CWD}, branch main, HEAD bd69c3c\n");
    send_in_window(cx, handle, &slot, &own_comma);
    let (stored, running) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.active_chat().expect("the session");
            (chat.repo_warning.clone(), chat.running)
        })
    });
    assert_eq!(stored, None, "the comma-suffixed own folder warned");
    assert!(running, "the comma-suffixed own folder did not send");

    // "~" means the home folder: "~/dsh-rs-2026-12-21-audit-nope" expands
    // away from the session folder, and the warning names the raw path.
    cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("the session");
            v.sessions
                .get_mut(&id)
                .expect("the session")
                .running = false;
        })
    });
    let tilde_task = "Repo: ~/dsh-rs-2026-12-21-audit-nope\n";
    send_in_window(cx, handle, &slot, tilde_task);
    let stored = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat()
                .expect("the session")
                .repo_warning
                .clone()
        })
    });
    assert_eq!(
        stored.as_deref(),
        Some(
            format!("This task names ~/dsh-rs-2026-12-21-audit-nope but this session's folder is {CWD}. Press Send again to send it anyway.")
                .as_str()
        ),
        "the ~ path did not warn with its raw text"
    );
}

/// Type `text` into the test window's textarea and send what Enter would
/// send (the layout tests drive `send` directly, as the other tests do).
fn send_in_window(
    cx: &mut TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
    slot: &Rc<RefCell<Option<Entity<ChatView>>>>,
    text: &str,
) {
    cx.update_window(handle, |_, window, cx| {
        let view = slot
            .borrow()
            .as_ref()
            .expect("the view was never built")
            .clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value(text, window, cx));
            v.send(text, window, cx);
        });
    })
    .unwrap();
}

/// Design task step 5: the task list folded into the composer card — the
/// "TASK n/m" line is the first row inside the composer card, and the card
/// still sits below the transcript. A session with a `todo_write` list — and
/// one row so it is not empty, because the line lives in the with-messages
/// layout — draws the line at the top of the composer card.
#[gpui_kit::test]
async fn task_line_is_the_first_row_of_the_composer_card_below_the_transcript(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            if let Some(active) = view.active.clone() {
                if let Some(chat) = view.sessions.get_mut(&active) {
                    chat.state.items.push(Item {
                        kind: ItemKind::User,
                        text: "set up the task list".into(),
                        tool: None,
                        open: false,
                        approval: None,
                        changes: None,
                        time: None,
                    });
                    chat.state.todos = Some(vec![
                        TodoEntry {
                            content: "read the repo".into(),
                            status: TodoStatus::Completed,
                        },
                        TodoEntry {
                            content: "write the tool".into(),
                            status: TodoStatus::InProgress,
                        },
                        TodoEntry {
                            content: "add the card".into(),
                            status: TodoStatus::Pending,
                        },
                    ]);
                    // Window task: the dock no longer draws the folded header
                    // line (the title bar's counter carries it), so the list
                    // is unfolded here to be the composer's first row.
                    chat.todo_folded = false;
                }
            }
            view
        })
    })
    .await;
    let bounds = capture.borrow();
    let todo = match bounds.get("todo-card") {
        Some(b) => b,
        None => panic!(
            "no `todo-card` bounds; captured: {:?}",
            bounds.keys().collect::<Vec<_>>()
        ),
    };
    let composer = bounds.get("composer").expect("composer bounds");
    let conversation = bounds.get("conversation").expect("conversation bounds");
    assert!(
        todo.size.width > px(0.) && todo.size.height > px(0.),
        "the task-list card collapsed to zero size: {todo:?}"
    );
    // Inside the composer card: the task line's edges are within the card's —
    // step 5 folded the task list into the composer, so the line is the card's
    // first row, not a separate card above it.
    assert!(
        todo.origin.y >= composer.origin.y
            && todo.origin.y + todo.size.height
                <= composer.origin.y + composer.size.height
            && todo.origin.x >= composer.origin.x
            && todo.origin.x + todo.size.width
                <= composer.origin.x + composer.size.width,
        "the task line is not inside the composer card: line {todo:?}, composer {composer:?}"
    );
    // First row: the line's top edge sits at the top of the composer card
    // (within its 1 px border), ahead of the textarea and the bottom row.
    assert!(
        todo.origin.y <= composer.origin.y + px(4.),
        "the task line is not the first row of the composer card: line {todo:?}, composer {composer:?}"
    );
    // Below the transcript: the composer card's top edge is at or below the
    // transcript's bottom edge.
    assert!(
        composer.origin.y >= conversation.origin.y + conversation.size.height,
        "the composer card is not below the transcript: composer {composer:?}, transcript {conversation:?}"
    );
}

/// Draft travel (Juan 2026-12-25): a click that changes the session puts that
/// session's draft in the composer. A click runs inside `update_window`, so the
/// activation is called there and the composer is read in a later update.
#[gpui_kit::test]
async fn activating_a_session_restores_its_draft_in_the_composer(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    let a_id = cx.update(|app| {
        view.update(app, |v, _| v.active.clone().expect("the first session"))
    });

    // Session A has "draft A" typed in the composer.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea
                .update(cx, |t, cx| t.set_value("draft A", window, cx));
        });
    })
    .unwrap();

    // Session B exists with no draft.
    cx.update(|app| {
        view.update(app, |v, _| {
            v.ensure_session("session-b");
        })
    });

    // A click activates B: the composer empties.
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| v.activate("session-b", cx));
    })
    .unwrap();
    let value = cx.update(|app| {
        view.update(app, |v, cx| v.textarea.update(cx, |t, _| t.value().to_string()))
    });
    assert_eq!(value, "", "activating B did not empty the composer");

    // A click activates A again: "draft A" returns.
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| v.activate(&a_id, cx));
    })
    .unwrap();
    let value = cx.update(|app| {
        view.update(app, |v, cx| v.textarea.update(cx, |t, _| t.value().to_string()))
    });
    assert_eq!(value, "draft A", "activating A did not return its draft");
}

/// Go back on the first message (Juan 2026-12-25): the copy keeps the
/// source's folder and effort — not the settings' — and the message's text
/// lands in the composer, not erased by the empty draft `activate` queues.
/// The click runs inside `update_window`, as the button's handler does; the
/// composer is read in a later update, when the deferred write has run.
#[gpui_kit::test]
async fn go_back_on_the_first_message_keeps_its_text_in_the_composer(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // The session on screen: the folder CWD, the effort "xhigh", one
            // user message "fix the bug" in turn 1, no turn running.
            {
                let chat = view.active_chat_mut().expect("the session");
                chat.folder = Some(CWD.to_string());
                chat.effort = "xhigh".to_string();
            }
            let state = view.active_state_mut().unwrap();
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": "fix the bug" } ] }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/end", "seq": 3, "time": "2026-12-25T00:00:00Z",
                "data": {}
            })));
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            // The defaults point elsewhere: another effort and another folder.
            view.default_effort = "low".to_string();
            view.settings.folder = Some("/tmp/dsh-go-back-other".to_string());
            view
        })
    })
    .await;
    let old_id = cx.update(|app| view.update(app, |v, _| v.active.clone()));

    // The click runs inside `update_window`, as the button's handler does.
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| v.go_back(0, cx))
    })
    .unwrap();

    // A later update: another session on screen, the composer carries
    // "fix the bug", the copy keeps the source's folder and effort, and it
    // has no messages.
    let (new_id, value, folder, effort, count) = cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("a session on screen");
            let chat = v.sessions.get(&id).expect("the new session");
            let value = v.textarea.update(cx, |t, _| t.value().to_string());
            (
                id,
                value,
                chat.folder.clone(),
                chat.effort.clone(),
                chat.state.items.len(),
            )
        })
    });
    assert_ne!(
        old_id,
        Some(new_id.clone()),
        "go back did not open another session"
    );
    assert_eq!(
        value, "fix the bug",
        "the composer did not keep the message's text"
    );
    assert_eq!(
        folder,
        Some(CWD.to_string()),
        "the copy lost the source's folder"
    );
    assert_eq!(effort, "xhigh", "the copy did not keep the source's effort");
    assert_eq!(count, 0, "the copy has messages");
}

/// Attachments task (Juan 2026-12-25): a real file in the images folder for
/// the layout tests — an image marker counts only with a file behind it.
/// The file goes away on drop.
struct TempImage(Option<std::path::PathBuf>);

impl TempImage {
    fn new(name: &str) -> Self {
        let Some(dir) = images_dir() else {
            return Self(None);
        };
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(name);
        let _ = std::fs::write(&path, b"not really a png");
        Self(Some(path))
    }
}

impl Drop for TempImage {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Attachments task (Juan 2026-12-25): pasting an image keeps the text box
/// clean — the image becomes a card beside the text, no marker in the box —
/// and the sent text carries the marker; what cleans the box clears the
/// attachments.
#[gpui_kit::test]
async fn pasting_an_image_keeps_the_box_clean_and_the_sent_text_carries_the_marker(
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

    // The clipboard carries an image; Ctrl+V reaches the focused text box.
    cx.write_to_clipboard(ClipboardItem {
        entries: vec![ClipboardEntry::Image(Image {
            format: ImageFormat::Png,
            bytes: b"not really a png".to_vec(),
            id: 1,
        })],
    });
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.focus(window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.dispatch_action(handle, InputPaste);

    // The box stays empty; the image is one attachment card; the file is
    // saved in the images folder under the name `save_pasted_image` gave.
    let (value, attachments) = cx.update(|app| {
        view.update(app, |v, cx| {
            let value = v.textarea.update(cx, |t, _| t.value().to_string());
            (value, v.attachments.clone())
        })
    });
    assert_eq!(value, "", "the pasted image left a marker in the text box");
    assert_eq!(
        attachments.len(),
        1,
        "the pasted image did not become one card: {attachments:?}"
    );
    let Attachment::Image(path) = &attachments[0] else {
        panic!("the pasted image is not an Image attachment: {:?}", attachments[0]);
    };
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .expect("the image name")
        .to_string();
    assert!(
        name.ends_with(".png"),
        "the pasted image is not a png: {name}"
    );
    assert!(path.is_file(), "the pasted image was not saved");

    // The sent text carries the marker; the queue keeps the sent form and
    // the box cleans with it — attachments included.
    let (stored, queue, value, attachments) = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx| {
                let stored = v.composer_stored(cx);
                let active = v.active.clone().expect("a session");
                if let Some(chat) = v.sessions.get_mut(&active) {
                    chat.running = true;
                }
                v.send(&stored, window, cx);
                let chat = v.sessions.get(&active).expect("the chat");
                let value = v.textarea.update(cx, |t, _| t.value().to_string());
                (
                    stored,
                    chat.queue.clone(),
                    value,
                    v.attachments.clone(),
                )
            })
        })
        .unwrap();
    assert!(
        stored.contains(&format!("[image: {name}]")),
        "the sent text does not carry the marker: {stored:?}"
    );
    assert_eq!(
        queue,
        vec![stored],
        "the queued text is not the sent form: {queue:?}"
    );
    assert_eq!(value, "", "the queue did not clean the text box");
    assert!(
        attachments.is_empty(),
        "the queue did not clear the attachments: {attachments:?}"
    );

    let _ = std::fs::remove_file(images_dir().expect("the images folder").join(&name));
}

/// Attachments task: changing the session and coming back restores the
/// cards — the draft carries them in the stored form — and another session
/// never carries them.
#[gpui_kit::test]
async fn change_session_and_back_restores_the_cards(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    let a_id = cx.update(|app| {
        view.update(app, |v, _| v.active.clone().expect("the first session"))
    });
    let image = TempImage::new(&format!("zz-switch-test-{}.jpg", std::process::id()));
    let image_path = image.0.clone().expect("the images folder");
    let file_path = std::path::PathBuf::from("/tmp/dsh-switch-note.txt");

    // Session A: one image card and one file card, "hola" in the box.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.attachments.push(Attachment::Image(image_path.clone()));
            v.attachments.push(Attachment::File(file_path.clone()));
            v.textarea
                .update(cx, |t, cx| t.set_value("hola", window, cx));
        });
    })
    .unwrap();

    // Session B exists with no draft.
    cx.update(|app| {
        view.update(app, |v, _| {
            v.ensure_session("session-b");
        })
    });

    // A click activates B: the cards stay in A's draft; B's box is empty.
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| v.activate("session-b", cx));
    })
    .unwrap();
    let (value, attachments, draft) = cx.update(|app| {
        view.update(app, |v, cx| {
            let value = v.textarea.update(cx, |t, _| t.value().to_string());
            let draft = v.sessions.get(&a_id).expect("session A").draft.clone();
            (value, v.attachments.clone(), draft)
        })
    });
    assert_eq!(value, "", "session B carried the composer's text");
    assert!(
        attachments.is_empty(),
        "session B carried the attachments: {attachments:?}"
    );
    assert!(
        draft.contains(&format!(
            "[image: {}]",
            image_path.file_name().unwrap().to_string_lossy()
        )) && draft.contains(&format!("[file: {}]", file_path.display())),
        "session A's draft lost the cards: {draft:?}"
    );

    // A click activates A again: the cards come back, in their order.
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| v.activate(&a_id, cx));
    })
    .unwrap();
    let (value, attachments) = cx.update(|app| {
        view.update(app, |v, cx| {
            let value = v.textarea.update(cx, |t, _| t.value().to_string());
            (value, v.attachments.clone())
        })
    });
    assert_eq!(value, "hola", "coming back did not restore the text");
    assert_eq!(
        attachments,
        vec![
            Attachment::Image(image_path.clone()),
            Attachment::File(file_path)
        ],
        "coming back did not restore the cards"
    );
}

/// Attachments task: "Go back" on a message with attachments restores the
/// cards — the message's stored text splits into the box's text and the
/// view's attachments.
#[gpui_kit::test]
async fn go_back_restores_the_cards(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let image = TempImage::new(&format!("zz-go-back-test-{}.jpg", std::process::id()));
    let image_path = image.0.clone().expect("the images folder");
    let file_path = std::path::PathBuf::from("/tmp/dsh-go-back-note.txt");
    let stored = format!(
        "fix the bug\n\n[image: {}] [file: {}]",
        image_path.file_name().unwrap().to_string_lossy(),
        file_path.display()
    );
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // The session on screen: one user message in turn 1 whose
            // stored text carries an image marker and a file marker.
            {
                let chat = view.active_chat_mut().expect("the session");
                chat.folder = Some(CWD.to_string());
            }
            let state = view.active_state_mut().unwrap();
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": stored } ] }
            })));
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/end", "seq": 3, "time": "2026-12-25T00:00:00Z",
                "data": {}
            })));
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;

    // The click runs inside `update_window`, as the button's handler does.
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| v.go_back(0, cx))
    })
    .unwrap();

    // A later update: the copy's box carries the text, the view the cards.
    let (value, attachments) = cx.update(|app| {
        view.update(app, |v, cx| {
            let value = v.textarea.update(cx, |t, _| t.value().to_string());
            (value, v.attachments.clone())
        })
    });
    assert_eq!(
        value, "fix the bug",
        "go back did not restore the message's text"
    );
    assert_eq!(
        attachments,
        vec![
            Attachment::Image(image_path.clone()),
            Attachment::File(file_path)
        ],
        "go back did not restore the cards"
    );

    // The cards draw: the attachments row has bounds inside the box.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    assert!(
        bounds.contains_key("attachments-row"),
        "the cards did not draw after go back"
    );
    drop(bounds);
}

/// Attachments task: the ✕ of one card removes only that one — the rest
/// stay, in their order.
#[gpui_kit::test]
async fn the_remove_button_drops_one_of_two(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let image = TempImage::new(&format!("zz-remove-test-{}.jpg", std::process::id()));
    let image_path = image.0.clone().expect("the images folder");
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.attachments.push(Attachment::Image(image_path.clone()));
            view.attachments.push(Attachment::File(std::path::PathBuf::from(
                "/tmp/dsh-remove-note.txt",
            )));
            view
        })
    })
    .await;

    // The ✕ of the first card: only the image goes.
    cx.update(|app| {
        view.update(app, |v, cx| v.remove_attachment(0, cx))
    });
    let attachments = cx.update(|app| view.update(app, |v, _| v.attachments.clone()));
    assert_eq!(
        attachments,
        vec![Attachment::File(std::path::PathBuf::from(
            "/tmp/dsh-remove-note.txt"
        ))],
        "the ✕ did not remove exactly one card"
    );

    // An out-of-range index does nothing.
    cx.update(|app| {
        view.update(app, |v, cx| v.remove_attachment(5, cx))
    });
    let attachments = cx.update(|app| view.update(app, |v, _| v.attachments.clone()));
    assert_eq!(attachments.len(), 1, "an out-of-range ✕ changed the cards");
}

/// Attachments task: the cards stay inside the box — at 1600 and at 560 px
/// wide, with cards that wrap — and the hint stays centred in the space
/// below them.
#[gpui_kit::test]
async fn the_cards_stay_inside_the_box_at_both_widths(cx: &mut TestAppContext) {
    let image = TempImage::new(&format!("zz-inside-test-{}.png", std::process::id()));
    for width in [1600., 560.] {
        let capture = probe();
        let cap = capture.clone();
        let image_path = image.0.clone().expect("the images folder");
        let (_view, handle) = open_bare_view(cx, width, HEIGHT, move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.attachments.push(Attachment::Image(image_path.clone()));
                for i in 0..3 {
                    view.attachments.push(Attachment::File(std::path::PathBuf::from(format!(
                        "/tmp/dsh-inside-a-really-long-file-name-{i}.txt"
                    ))));
                }
                view
            })
        })
        .await;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let bounds = capture.borrow();
        let box_bounds = bounds
            .get("text-box")
            .cloned()
            .expect("no text-box bounds");
        let row = bounds
            .get("attachments-row")
            .cloned()
            .expect("no attachments-row bounds");
        drop(bounds);
        assert!(
            row.size.width > px(0.) && row.size.height > px(0.),
            "the attachments row has no size at {width} px: {row:?}"
        );
        assert!(
            row.origin.x >= box_bounds.origin.x
                && row.origin.x + row.size.width <= box_bounds.origin.x + box_bounds.size.width,
            "the attachments row is outside the box at {width} px: row {row:?}, box {box_bounds:?}"
        );
        assert!(
            row.origin.y >= box_bounds.origin.y,
            "the attachments row starts above the box at {width} px: row {row:?}, box {box_bounds:?}"
        );
    }
}

/// Attachments task part 3 (Juan 2026-12-25): dropping files on the chat
/// area — one image and one text file — gives one `Image` and one `File`;
/// the sent text carries both markers.
#[gpui_kit::test]
async fn dropping_an_image_and_a_file_gives_one_card_each(cx: &mut TestAppContext) {
    // The dropped files: a real png and a text file in a temp folder —
    // add_paths saves a copy of the image into the images folder.
    let dir = std::env::temp_dir().join(format!(
        "dsh-drop-test-{}-{}",
        std::process::id(),
        nanos()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let _folder = TempFolder::new(dir.clone());
    let image_path = dir.join("dropped.png");
    let _ = std::fs::write(&image_path, b"not really a png");
    let text_path = dir.join("dropped-note.txt");
    let _ = std::fs::write(&text_path, b"hola");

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

    // The drop: the files enter the window over the chat area, then the
    // submit lands on it.
    let paths = ExternalPaths(
        [image_path.clone(), text_path.clone()]
            .into_iter()
            .collect(),
    );
    let position = Point::new(px(WIDTH / 2.), px(HEIGHT / 2.));
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
        window.dispatch_event(
            FileDropEvent::Entered { position, paths }.to_platform_input(),
            cx,
        );
        window.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), cx);
    })
    .unwrap();

    // One Image and one File.
    let attachments = cx.update(|app| view.update(app, |v, _| v.attachments.clone()));
    assert_eq!(
        attachments.len(),
        2,
        "the drop did not give one card per file: {attachments:?}"
    );
    assert!(
        matches!(attachments[0], Attachment::Image(_)),
        "the image did not become an Image: {attachments:?}"
    );
    assert_eq!(
        attachments[1],
        Attachment::File(text_path.clone()),
        "the text file did not become a File"
    );

    // The sent text carries both markers: the image's saved name and the
    // text file's absolute path.
    let (queue, saved_image) = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx| {
                let stored = v.composer_stored(cx);
                // The send clears the attachments with the box, so the
                // saved image's path goes first.
                let saved = match v.attachments.first() {
                    Some(Attachment::Image(path)) => Some(path.clone()),
                    _ => None,
                };
                let active = v.active.clone().expect("a session");
                if let Some(chat) = v.sessions.get_mut(&active) {
                    chat.running = true;
                }
                v.send(&stored, window, cx);
                let chat = v.sessions.get(&active).expect("the chat");
                (chat.queue.clone(), saved)
            })
        })
        .unwrap();
    let saved_image = saved_image.expect("the saved image");
    let image_name = saved_image
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the image name")
        .to_string();
    assert!(
        queue[0].contains(&format!("[image: {image_name}]")),
        "the sent text lacks the image marker: {:?}",
        queue[0]
    );
    assert!(
        queue[0].contains(&format!("[file: {}]", text_path.display())),
        "the sent text lacks the file marker: {:?}",
        queue[0]
    );

    // Cleanup: the saved image copy and the temp folder.
    let _ = std::fs::remove_file(saved_image);
    let _ = std::fs::remove_file(image_path);
    let _ = std::fs::remove_file(text_path);
    let _ = std::fs::remove_dir(dir);
}

/// Attachments task part 3: the same file twice is added once — the second
/// drop of a path already held gives no new card.
#[gpui_kit::test]
async fn the_same_file_twice_gives_one_card(cx: &mut TestAppContext) {
    let file_path = std::path::PathBuf::from("/tmp/dsh-twice-note.txt");
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // The same path twice in one drop.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.add_paths(vec![file_path.clone(), file_path.clone()], cx);
        })
    });
    let attachments = cx.update(|app| view.update(app, |v, _| v.attachments.clone()));
    assert_eq!(
        attachments,
        vec![Attachment::File(file_path.clone())],
        "the same path twice did not give one card"
    );

    // A drop of the path again adds nothing.
    let paths = ExternalPaths([file_path].into_iter().collect());
    let position = Point::new(px(WIDTH / 2.), px(HEIGHT / 2.));
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
        window.dispatch_event(
            FileDropEvent::Entered { position, paths }.to_platform_input(),
            cx,
        );
        window.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), cx);
    })
    .unwrap();
    let attachments = cx.update(|app| view.update(app, |v, _| v.attachments.clone()));
    assert_eq!(
        attachments,
        vec![Attachment::File(std::path::PathBuf::from(
            "/tmp/dsh-twice-note.txt"
        ))],
        "the second drop added the path again"
    );
}

/// Attachments fix (Juan 2026-12-25): the same image dropped twice is
/// added once — the second drop's bytes equal the attached image's, even
/// though the saved copy carries a new name.
#[gpui_kit::test]
async fn the_same_image_twice_gives_one_card(cx: &mut TestAppContext) {
    // The dropped image: a file in a temp folder — add_paths saves a copy
    // of it into the images folder.
    let dir = std::env::temp_dir().join(format!(
        "dsh-drop-twice-{}-{}",
        std::process::id(),
        nanos()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let _folder = TempFolder::new(dir.clone());
    let image_path = dir.join("dropped.png");
    let _ = std::fs::write(&image_path, b"not really a png");

    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            view
        })
    })
    .await;

    // The same image dropped twice: two drops, one path each.
    for _ in 0..2 {
        cx.update(|app| {
            view.update(app, |v, cx| {
                v.add_paths(vec![image_path.clone()], cx);
            })
        });
    }
    let attachments = cx.update(|app| view.update(app, |v, _| v.attachments.clone()));
    assert_eq!(
        attachments.len(),
        1,
        "the same image twice did not give one card: {attachments:?}"
    );
    assert!(
        matches!(attachments[0], Attachment::Image(_)),
        "the image did not become an Image: {attachments:?}"
    );

    // Cleanup: the saved image copy and the temp folder.
    if let Attachment::Image(path) = &attachments[0] {
        let _ = std::fs::remove_file(path);
    }
    let _ = std::fs::remove_file(image_path);
    let _ = std::fs::remove_dir(dir);
}

/// The `/compact` command and the unknown-command guard, seen through the
/// window. A one-word `/…` that is not a known command is not sent: one muted
/// line appears and the text stays in the composer.
#[gpui_kit::test]
async fn an_unknown_command_shows_one_muted_line_and_keeps_the_text(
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
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("/xyz", window, cx));
            v.send("/xyz", window, cx);
        });
    })
    .unwrap();

    let (notice, draft, running, queued) = cx.update(|app| {
        view.update(app, |v, cx| {
            let chat = v.active_chat().expect("the session");
            let draft = v.textarea.update(cx, |t, _| t.value().to_string());
            (
                last_notice_of(&chat.state.items),
                draft,
                chat.running,
                !chat.queue.is_empty(),
            )
        })
    });
    assert_eq!(notice.as_deref(), Some("Unknown command: /xyz"));
    assert_eq!(
        draft, "/xyz",
        "the unknown command was cleared from the composer"
    );
    assert!(!running, "the unknown command was sent");
    assert!(!queued, "the unknown command was queued");
}

/// The context detail task: the "Compact now" button calls `send_compact`
/// with `from_button` true — the text box keeps its text (no clean, no focus
/// steal) and the draft stays the user's; the ordinary compact still cleans
/// the text box and clears the draft.
#[gpui_kit::test]
async fn a_button_compact_leaves_the_text_box_as_it_was(cx: &mut TestAppContext) {
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), Rc::new(RefCell::new(HashMap::new())));
            view.initialized = true;
            view
        })
    })
    .await;

    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            let session_id = v.active.clone().expect("a session");
            // The user's own draft, typed in the box.
            v.textarea.update(cx, |t, cx| t.set_value("my draft", window, cx));
            if let Some(chat) = v.sessions.get_mut(&session_id) {
                chat.draft = "my draft".to_string();
            }
            // The button's compact: the text box and the draft stay.
            v.send_compact(&session_id, None, true, window, cx);
            let value = v.textarea.update(cx, |t, _| t.value().to_string());
            let draft = v.sessions.get(&session_id).map(|c| c.draft.clone());
            assert_eq!(value, "my draft", "the button compact cleaned the text box");
            assert_eq!(
                draft.as_deref(),
                Some("my draft"),
                "the button compact touched the draft"
            );
            // The ordinary compact still cleans the text box and clears the
            // draft.
            v.send_compact(&session_id, None, false, window, cx);
            let value = v.textarea.update(cx, |t, _| t.value().to_string());
            let draft = v.sessions.get(&session_id).map(|c| c.draft.clone());
            assert_eq!(value, "", "the ordinary compact did not clean the text box");
            assert_eq!(
                draft.as_deref(),
                Some(""),
                "the ordinary compact did not clear the draft"
            );
        });
    })
    .unwrap();
}

/// Notice alignment task (Juan 2027-01-01): the build notice line aligns
/// with the composer's controls on the start card — its text starts at
/// the same x as the "+ Attach" text, the `x` ends at the right edge of
/// Send — and the text, the button and the `x` stay inside the card. In
/// the 600x400 window the text wraps to a second line; the button and
/// the `x` keep their size and everything stays inside the card.
#[gpui_kit::test]
async fn the_build_notice_line_aligns_with_the_composer_controls(
    cx: &mut TestAppContext,
) {
    const NOTICE: &str = "A new version of Rustia is ready. Close and open it to use it.";
    std::fs::create_dir_all(CWD).expect("create the test dir");

    /// One window with the build notice standing, one frame drawn. The
    /// row writes its bounds to the probe as the other controls do; the
    /// test reads the elements' real bounds with `find`, as the other
    /// tests do.
    async fn open_with_build_notice(
        cx: &mut TestAppContext,
        width: f32,
        height: f32,
    ) -> (Probe, gpui_kit::AnyWindowHandle) {
        let capture = probe();
        let cap = capture.clone();
        let (view, handle) = open_bare_view(cx, width, height, move |window, cx| {
            cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
        })
        .await;
        cx.update(|app| {
            view.update(app, |v, cx| {
                crate::notices::set(&mut v.build_notice, NOTICE.to_string());
                cx.notify();
            })
        });
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        (capture, handle)
    }

    /// The alignment of one draw: everything inside the card, the text's
    /// left edge at the "+ Attach" text's left edge, the `x`'s right edge
    /// at Send's right edge, within 1 px. Returns the sizes to compare
    /// across windows.
    fn assert_alignment(
        cx: &mut TestAppContext,
        what: &str,
        capture: &Probe,
        handle: gpui_kit::AnyWindowHandle,
    ) -> (Pixels, Pixels, Pixels, Pixels, Pixels) {
        let card = capture
            .borrow()
            .get("composer")
            .cloned()
            .expect("composer bounds");
        let mut sizes = None;
        cx.update_window(handle, |_, window, _cx| {
            let text = window.find("notice-text-build-notice").bounds();
            let x = window.find("notice-x-build-notice").bounds();
            let button = window.find("close-rustia").bounds();
            let attach = window.find("attach-text").bounds();
            let send = window.find("send").bounds();

            assert_bounds_inside(
                &format!("the notice text in the start card ({what})"),
                text,
                card,
            );
            assert_bounds_inside(
                &format!("the Close Rustia button in the start card ({what})"),
                button,
                card,
            );
            assert_bounds_inside(
                &format!("the notice x in the start card ({what})"),
                x,
                card,
            );
            assert!(
                (f32::from(text.origin.x) - f32::from(attach.origin.x)).abs() <= 1.,
                "the notice text left edge {:?} is not at the \"+ Attach\" text left edge {:?} ({what})",
                text.origin.x,
                attach.origin.x
            );
            let x_right = f32::from(x.origin.x) + f32::from(x.size.width);
            let send_right = f32::from(send.origin.x) + f32::from(send.size.width);
            assert!(
                (x_right - send_right).abs() <= 1.,
                "the notice x right edge {x_right} is not at Send's right edge {send_right} ({what}): card {card:?}, x {x:?}, send {send:?}"
            );
            sizes = Some((
                text.size.height,
                button.size.width,
                button.size.height,
                x.size.width,
                x.size.height,
            ));
        })
        .unwrap();
        sizes.expect("the draw never ran")
    }

    // The wide window: one line, aligned with the controls.
    let (wide, wide_handle) = open_with_build_notice(cx, 1200., 800.).await;
    let (wide_text_h, wide_btn_w, wide_btn_h, wide_x_w, wide_x_h) =
        assert_alignment(cx, "1200x800", &wide, wide_handle);

    // The 600x400 window: the text wraps to a second line; the button
    // and the `x` keep their size.
    let (narrow, narrow_handle) = open_with_build_notice(cx, 600., 400.).await;
    let (narrow_text_h, narrow_btn_w, narrow_btn_h, narrow_x_w, narrow_x_h) =
        assert_alignment(cx, "600x400", &narrow, narrow_handle);

    assert!(
        narrow_text_h > wide_text_h,
        "the notice text did not wrap in the 600x400 window: wide {wide_text_h:?}, narrow {narrow_text_h:?}"
    );
    assert_eq!(
        (narrow_btn_w, narrow_btn_h),
        (wide_btn_w, wide_btn_h),
        "the Close Rustia button changed size in the 600x400 window"
    );
    assert_eq!(
        (narrow_x_w, narrow_x_h),
        (wide_x_w, wide_x_h),
        "the notice x changed size in the 600x400 window"
    );
}
