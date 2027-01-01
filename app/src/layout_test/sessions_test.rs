use super::*;

/// Piece 10 step 3: a pending approval card whose target is 200 lines must
/// keep the window layout intact — the target block scrolls inside its
/// 240 px cap instead of growing the transcript row, and the controls stay
/// inside the window.
#[gpui_kit::test]
async fn approval_card_with_200_line_target_keeps_the_layout(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            let target = (0..200)
                .map(|i| format!("echo line {i} with some padding text to wrap"))
                .collect::<Vec<_>>()
                .join("\n");
            view.active_state_mut().unwrap().apply(crate::state::AppMsg::ApprovalRequest {
                id: 7,
                params: serde_json::json!({
                    "sessionId": "s1",
                    "toolName": "bash",
                    "target": target,
                    "mode": "danger-full-access",
                    "justification": "layout test justification",
                    "rule": "defer.layout-test",
                }),
            });
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;
    assert_regions_inside_window(&capture);

    // The target block is the probe on the card's command block: it must
    // exist, have a positive size, and stay at or below its 240 px cap (the
    // 200-line content scrolls inside it instead of growing the row).
    let bounds = capture.borrow();
    let target = match bounds.get("approval-target") {
        Some(b) => b,
        None => panic!(
            "no bounds captured for `approval-target`; captured: {:?}",
            bounds.keys().collect::<Vec<_>>()
        ),
    };
    assert!(
        target.size.width > px(0.) && target.size.height > px(0.),
        "the approval target block collapsed: {target:?}"
    );
    assert!(
        target.size.height <= px(241.),
        "the 200-line target block grew past its scroll cap: {target:?}"
    );
    assert!(
        target.origin.y + target.size.height <= px(HEIGHT),
        "the approval card extends below the window bottom: {target:?}"
    );
}

/// The turn grant ("Allow for this task"), card layout: a card whose
/// `canGrantTurn` is true shows the third button between the other two —
/// the probe wrapper around it — and the muted line under the buttons.
#[gpui_kit::test]
async fn the_grant_card_shows_the_third_button_and_the_note_under_them(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.active_state_mut().unwrap().apply(crate::state::AppMsg::ApprovalRequest {
                id: 7,
                params: serde_json::json!({
                    "sessionId": "s1",
                    "toolName": "bash",
                    "target": "ls $GRANT_VAR",
                    "mode": "danger-full-access",
                    "justification": "grant card layout test",
                    "rule": "defer.escalation-target-unknown",
                    "canGrantTurn": true,
                }),
            });
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;

    let bounds = capture.borrow();
    let grant_button = bounds
        .get("approval-grant-button")
        .cloned()
        .expect("the grant card has no grant button");
    assert!(
        grant_button.size.width > px(0.) && grant_button.size.height > px(0.),
        "the grant button collapsed: {grant_button:?}"
    );
    let buttons = bounds
        .get("approval-buttons")
        .cloned()
        .expect("the button row");
    let note = bounds
        .get("approval-grant-note")
        .cloned()
        .expect("the grant card has no note under the buttons");
    assert!(
        note.origin.y >= buttons.origin.y + buttons.size.height - px(1.),
        "the note does not sit under the buttons: {note:?} vs {buttons:?}"
    );
    assert!(
        note.size.height > px(0.),
        "the note collapsed: {note:?}"
    );
}

/// The per-session permission selector's "Auto": a request the engine offers
/// "Allow for this task" on (`canGrantTurn` true) is answered with the turn
/// grant by itself; a request without the offer stays waiting for the user.
/// Setup copied from `the_grant_card_shows_the_third_button_and_the_note_under_them`.
#[gpui_kit::test]
async fn auto_approve_answers_grant_turn_requests_and_asks_on_the_rest(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    // The two outcomes the test checks: (the first card answered and the
    // grant armed, the second card still pending).
    let outcome: Rc<RefCell<Option<(bool, bool, bool)>>> = Rc::new(RefCell::new(None));
    let out = outcome.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // The session on screen turns the permission selector to "Auto".
            let session_id = view.active.clone().expect("the first session");
            if let Some(chat) = view.sessions.get_mut(&session_id) {
                chat.auto_approve = true;
            }
            // A request the engine offers "Allow for this task" on: Auto
            // answers it by itself.
            view.on_server_msg(
                ServerMsg::Request {
                    id: 7,
                    method: "approval/request".into(),
                    params: serde_json::json!({
                        "sessionId": session_id,
                        "toolName": "bash",
                        "target": "ls $GRANT_VAR",
                        "mode": "danger-full-access",
                        "justification": "auto approve test",
                        "rule": "defer.escalation-target-unknown",
                        "canGrantTurn": true,
                    }),
                },
                cx,
            );
            let chat = view.sessions.get(&session_id).expect("the session");
            let answered = !chat.state.waiting_for_approval() && chat.state.turn_grant_active;
            // A second request without the offer: the card waits for Juan.
            view.on_server_msg(
                ServerMsg::Request {
                    id: 8,
                    method: "approval/request".into(),
                    params: serde_json::json!({
                        "sessionId": session_id,
                        "toolName": "write",
                        "target": "/tmp/outside.txt",
                        "mode": "danger-full-access",
                        "justification": "auto approve test",
                        "rule": "defer.escalation-outside-home",
                    }),
                },
                cx,
            );
            let chat = view.sessions.get(&session_id).expect("the session");
            let waiting = chat.state.waiting_for_approval();
            let grant_still_armed = chat.state.turn_grant_active;
            *out.borrow_mut() = Some((answered, waiting, grant_still_armed));
            view
        })
    })
    .await;

    let (answered, waiting, grant_still_armed) =
        outcome.borrow().expect("the build closure ran");
    assert!(
        answered,
        "Auto left the canGrantTurn request waiting for the user"
    );
    assert!(
        waiting,
        "the request without canGrantTurn did not wait for the user"
    );
    assert!(
        grant_still_armed,
        "the turn grant died when the second ask arrived"
    );
}

/// A card the rule does not cover keeps the card as it is: the two buttons
/// and no grant button, no note.
#[gpui_kit::test]
async fn a_plain_card_keeps_two_buttons_and_no_grant_note(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.active_state_mut().unwrap().apply(crate::state::AppMsg::ApprovalRequest {
                id: 7,
                params: serde_json::json!({
                    "sessionId": "s1",
                    "toolName": "write",
                    "target": "/tmp/outside.txt",
                    "mode": "danger-full-access",
                    "justification": "plain card layout test",
                    "rule": "defer.escalation-outside-home",
                }),
            });
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;

    let bounds = capture.borrow();
    assert!(
        bounds.get("approval-buttons").is_some(),
        "the plain card lost its button row: {:?}",
        bounds.keys().collect::<Vec<_>>()
    );
    assert!(
        bounds.get("approval-grant-button").is_none(),
        "a plain card shows the grant button"
    );
    assert!(
        bounds.get("approval-grant-note").is_none(),
        "a plain card shows the grant note"
    );
}

/// Red warning on the card (driver/kernel task): a request carrying
/// `warning` draws the line inside the card — the probe lies within the
/// card's bounds — and never offers "Allow for this task", even when the
/// rule covers the turn (`canGrantTurn` true).
#[gpui_kit::test]
async fn the_warning_card_draws_its_line_inside_and_never_offers_the_grant(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.active_state_mut().unwrap().apply(crate::state::AppMsg::ApprovalRequest {
                id: 7,
                params: serde_json::json!({
                    "sessionId": "s1",
                    "toolName": "bash",
                    "target": "sudo make -C /lib/modules/build",
                    "mode": "danger-full-access",
                    "justification": "warning card layout test",
                    "rule": "defer.kernel-change",
                    "canGrantTurn": true,
                    "warning": "This changes the kernel. The NVIDIA driver must be built again for it.",
                }),
            });
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;

    let bounds = capture.borrow();
    let warning = bounds
        .get("approval-warning")
        .cloned()
        .expect("the warning card has no warning line");
    assert!(
        warning.size.width > px(0.) && warning.size.height > px(0.),
        "the warning line collapsed: {warning:?}"
    );
    let card = bounds
        .get("approval-card")
        .cloned()
        .expect("no bounds captured for `approval-card`");
    assert_bounds_inside("the warning line", warning, card);
    assert!(
        bounds.get("approval-grant-button").is_none(),
        "the warning card offers Allow for this task"
    );
}

/// The turn grant's amber line (piece: allow for this task): answering a
/// coverable card with `allowed-turn` arms it, and the line above the
/// composer counts the covered calls — each an `approval/decided` with
/// decidedBy `turn-grant`. Revoke drops the line at once, and so does the
/// turn ending. Window dock task STEP 2: the line sits above the dock in
/// the reading column, so arming it eats the transcript's height — the
/// dock never moves (probes persist across frames, positions do not).
#[gpui_kit::test]
async fn the_grant_line_counts_commands_and_dies_with_revoke_or_turn_end(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // One message, so the session is not empty and the bottom stack
            // (where the amber line lives) draws.
            view.active_state_mut().unwrap().apply(crate::state::AppMsg::Event(
                serde_json::json!({
                    "type": "user/message",
                    "seq": 1,
                    "time": "2026-12-22T00:00:00Z",
                    "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                              "content": [ { "type": "text", "text": "hi" } ] }
                }),
            ));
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
    let transcript_h = |cx: &mut TestAppContext| {
        cx.update(|app| {
            view.update(app, |v, _| {
                v.bounds_probe
                    .borrow()
                    .get("transcript")
                    .map(|b| b.size.height)
            })
        })
        .expect("the transcript probe")
    };
    let dock_top = |cx: &mut TestAppContext| {
        cx.update(|app| {
            view.update(app, |v, _| {
                v.bounds_probe.borrow().get("dock").map(|b| b.origin.y)
            })
        })
        .expect("the dock probe")
    };
    let grant_text = |cx: &mut TestAppContext| {
        cx.update(|app| {
            view.update(app, |v, _| {
                v.text_probe
                    .borrow()
                    .get("grant-line-text")
                    .cloned()
            })
        })
        .expect("the text probe")
    };

    // A coverable card, with the click guard's 500 ms already behind it.
    cx.update(|app| {
        view.update(app, |v, _| {
            let st = v.active_state_mut().expect("the active session");
            st.apply(crate::state::AppMsg::ApprovalRequest {
                id: 7,
                params: serde_json::json!({
                    "sessionId": "s1",
                    "toolName": "bash",
                    "target": "ls $GRANT_VAR",
                    "mode": "danger-full-access",
                    "justification": "grant line test",
                    "rule": "defer.escalation-target-unknown",
                    "canGrantTurn": true,
                }),
            });
            let idx = st.items.len() - 1;
            v.active_chat_mut()
                .expect("the active session")
                .approval_shown_at
                .insert(idx, Instant::now() - Duration::from_secs(1));
        })
    });

    redraw(cx);
    let transcript_before = transcript_h(cx);
    let dock_before = dock_top(cx);
    assert!(
        capture.borrow().get("grant-line").is_none(),
        "the line shows before the grant is armed"
    );

    // "Allow for this task": the grant arms, the line shows. The bottom
    // stack is pinned to the column's bottom, so the line eats the
    // conversation's height instead of moving the composer card.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            let idx = v.active_chat().expect("the active session").state.items.len() - 1;
            v.answer_approval(idx, crate::ApprovalChoice::Turn, window, cx);
        })
    })
    .unwrap();
    redraw(cx);
    assert!(
        capture.borrow().get("grant-line").is_some(),
        "answering allowed-turn did not arm the line"
    );
    assert_eq!(
        grant_text(cx),
        "Full access for this task · 0 commands",
        "the armed line does not count zero commands"
    );
    let transcript_with_line = transcript_h(cx);
    assert!(
        transcript_with_line + px(20.) < transcript_before,
        "the armed line did not take height from the transcript: {transcript_before} -> {transcript_with_line}"
    );
    // The dock is static: the line eats the transcript, not the dock.
    assert!(
        (dock_top(cx) - dock_before).abs() <= px(1.),
        "the armed line moved the dock: {dock_before} -> {:?}",
        dock_top(cx)
    );

    // Two covered calls and one user decision: only the covered ones count.
    cx.update(|app| {
        view.update(app, |v, _| {
            let st = v.active_state_mut().expect("the active session");
            for (id, decided_by) in [(1, "turn-grant"), (2, "turn-grant"), (3, "user")] {
                st.apply(crate::state::AppMsg::Event(serde_json::json!({
                    "type": "approval/decided",
                    "seq": 1,
                    "time": "2026-12-22T00:00:00Z",
                    "data": { "id": id, "toolName": "bash",
                              "callId": format!("call-{id}"),
                              "outcome": "allowed-once",
                              "decidedBy": decided_by }
                })));
            }
        })
    });
    redraw(cx);
    assert_eq!(
        grant_text(cx),
        "Full access for this task · 2 commands",
        "the line does not count the covered calls"
    );

    // Revoke: the line goes at once, the conversation's height returns.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.revoke_grant(cx);
        })
    });
    redraw(cx);
    let transcript_after_revoke = transcript_h(cx);
    assert!(
        (transcript_after_revoke - transcript_before).abs() <= px(1.),
        "Revoke did not drop the line: {transcript_before} -> {transcript_with_line} -> {transcript_after_revoke}"
    );

    // Re-arm and end the turn: the line goes with it.
    cx.update(|app| {
        view.update(app, |v, _| {
            let st = v.active_state_mut().expect("the active session");
            st.turn_grant_active = true;
            st.turn_grant_commands = 5;
            st.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "turn/end",
                "seq": 1,
                "time": "2026-12-22T00:00:00Z",
                "data": { "turn": 1, "reason": { "kind": "completed" } }
            })));
        })
    });
    redraw(cx);
    let transcript_after_turn_end = transcript_h(cx);
    assert!(
        (transcript_after_turn_end - transcript_before).abs() <= px(1.),
        "turn/end did not drop the line: {transcript_before} -> {transcript_after_turn_end}"
    );
}

/// Whole path (piece 10 step 3): a real `Client` against a fake server
/// whose only job is to answer `initialize`, driven through the production
/// event pump. After the response arrives the view must be `initialized`
/// and Send enabled.
///
/// This is the test the lost-message bug failed: the pump awaited
/// `rx.recv().await` for the wake-up alone and dropped the message it
/// returned, so the lone initialize response never reached
/// `on_server_msg` and the window stayed on "connecting…".
///
/// Ordering note: the deterministic test scheduler forbids wake-ups from
/// threads other than the test's, so the response must already be queued
/// when the pump task first polls. The fake server touches a done-file
/// after answering (plus a short settle), and the test waits for that
/// file before opening the window. The old pump line still fails this
/// test: it drops the queued message `recv` returned, so the view never
/// initializes.
#[gpui_kit::test]
async fn pump_delivers_the_initialize_response_to_the_view(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let opts = ClientOpts {
        // The fake server never touches the directory; /tmp always exists
        // (the layout-test CWD may not).
        cwd: "/tmp".into(),
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: "xhigh".into(),
        max_tokens: 8192,
    };
    // The done-file lets the test know the fake server answered without
    // consuming the channel (only the pump may do that).
    let done = std::env::temp_dir().join(format!("dsh-app-pump-test-{}.done", std::process::id()));
    let _ = std::fs::remove_file(&done);
    // The fake server answers the first line it reads, signals, then keeps
    // reading lines until stdin closes, so it stays alive like a real
    // server: the view now sends a startup `session/list` request (piece 10
    // step 4b), which the old single trailing read would consume before
    // exiting. The settle sleep lets the client's reader thread deliver
    // the answer into the channel before the test looks away.
    let client = Client::spawn_with(
        "/bin/sh",
        &[
            "-c",
            &format!(
                "read _line; printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"ok\":true}}}}'; sleep 0.1; touch '{}'; while read _rest; do :; done",
                done.display()
            ),
        ],
        &opts,
    )
    .expect("spawn fake server");

    // Wait until the fake server has answered and the reply is queued.
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done.exists() {
        assert!(
            Instant::now() < deadline,
            "the fake server never answered initialize"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(50));
    let _ = std::fs::remove_file(&done);

    let capture = probe();
    let cap = capture.clone();
    let view_slot: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
    let slot = view_slot.clone();
    let (_handle, _content) = cx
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
                    *slot.borrow_mut() = Some(view.clone());
                    view
                },
            )
        })
        .await
        .expect("open test window");

    // Let the pump run. The fake server's answer wakes the pump from its
    // reader thread; re-run the executor until the view is initialized.
    let deadline = Instant::now() + Duration::from_secs(5);
    let (initialized, send_enabled) = loop {
        cx.run_until_parked();
        let state = {
            let view = view_slot
                .borrow()
                .as_ref()
                .expect("the view was never built")
                .clone();
            cx.update(|app| view.update(app, |v, _| (v.initialized, v.send_enabled())))
        };
        if state.0 || Instant::now() >= deadline {
            break state;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        initialized,
        "the view never became initialized: the pump lost the initialize response"
    );
    assert!(
        send_enabled,
        "Send stayed disabled after initialize: send_enabled={send_enabled}"
    );

    // Take the client out of the view and leak it. Dropping it would send
    // Shutdown: the writer closes the fake server's stdin, the server
    // exits, the reader sees EOF and sends `Died` — a wake-up from the
    // reader thread that trips the deterministic scheduler's thread
    // assertion once the test body is already over. Leaking the client
    // keeps the fake server (and the parked pump) alive until the test
    // process exits.
    let taken = cx.update(|app| {
        let view = view_slot
            .borrow()
            .as_ref()
            .expect("the view was never built")
            .clone();
        view.update(app, |v, _| v.client.take())
    });
    std::mem::forget(taken);
}

/// Piece 10 step 4b: an event for a session that is not on screen folds
/// into that session only; the session on screen keeps its transcript.
#[gpui_kit::test]
async fn background_events_touch_only_their_session(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    let a_id = cx.update(|app| {
        view.update(app, |v, _| {
            let a = v.active.clone().expect("the first session");
            // B appears the way a notification for an unknown session does.
            v.ensure_session("session-b");
            a
        })
    });

    let event = serde_json::json!({
        "type": "user/message",
        "seq": 1,
        "time": "2026-12-18T00:00:00Z",
        "data": {
            "content": [ { "type": "text", "text": "hola desde B" } ],
            "source": { "kind": "user" }
        }
    });
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(
                ServerMsg::Notification {
                    method: "session.event".into(),
                    params: serde_json::json!({ "sessionId": "session-b", "event": event }),
                },
                cx,
            );
        })
    });

    let (active, a_items, b_items) = cx.update(|app| {
        view.update(app, |v, _| {
            let a = v.sessions.get(&a_id).expect("session A");
            let b = v.sessions.get("session-b").expect("session B");
            (v.active.clone(), a.state.items.len(), b.state.items.len())
        })
    });
    assert_eq!(active.as_deref(), Some(a_id.as_str()), "the active session changed");
    assert_eq!(
        a_items, 0,
        "the session on screen folded an event that belongs to another session"
    );
    assert_eq!(
        b_items, 1,
        "the hidden session did not fold its own event"
    );
}

/// Piece 10 step 4b: opening a sidebar row loads its log with
/// `session/events`; the first message resumes exactly once, and the resume
/// answer lands before the prompt goes out.
#[gpui_kit::test]
async fn opening_a_row_resumes_once_before_the_first_prompt(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-resume-order.txt",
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

    // The startup list brings the row for sess-loaded.
    pump_view_until(cx, &view, "the startup session/list answer", |v| {
        v.rows.iter().any(|r| r.id == "sess-loaded")
    });

    // Click the row: the log loads with session/events.
    cx.update(|app| {
        view.update(app, |v, cx| v.open_session("sess-loaded", cx));
    });
    pump_view_until(cx, &view, "the session/events answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.loaded)
    });

    // First message: the resume goes out before the prompt.
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            // Type the message, then send what Enter would send.
            v.textarea.update(cx, |t, cx| t.set_value("hola", window, cx));
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            v.send(&text, window, cx);
        });
    })
    .unwrap();
    // `resumed` is set only by the resume-OK branch, and that branch is
    // what sends the prompt; the prompt's own answer clears prompt_id
    // again, often within the same pump, so the frame order in the record
    // file (asserted below) is the stable evidence for resume-before-prompt.
    pump_view_until(cx, &view, "the resume answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.resumed)
    });
    pump_view_until(cx, &view, "the prompt answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| !c.running)
    });

    let frames = std::fs::read_to_string(&rec).expect("the record file");
    let pos = |m: &str| {
        frames
            .find(m)
            .unwrap_or_else(|| panic!("no {m} frame reached the server"))
    };
    let (events, resume, prompt) = (pos("session/events"), pos("session/resume"), pos("session/prompt"));
    assert!(
        events < resume && resume < prompt,
        "the resume did not happen before the prompt: events={events} resume={resume} prompt={prompt}"
    );
    assert_eq!(frames.matches("session/events").count(), 1, "the log loaded twice");
    assert_eq!(
        frames.matches("session/resume").count(),
        1,
        "the session resumed more than once"
    );
    assert_eq!(frames.matches("session/prompt").count(), 1, "the prompt went out twice");
    assert!(
        frames.contains("\"text\":\"hola\""),
        "the prompt did not carry the draft text: {frames}"
    );
    let (draft, resumed, running) = cx.update(|app| {
        view.update(app, |v, cx| {
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            let c = v.sessions.get("sess-loaded").expect("sess-loaded");
            (text, c.resumed, c.running)
        })
    });
    assert_eq!(draft, "", "the textarea kept the draft after the prompt went out");
    assert!(resumed && !running, "the session did not finish the resume+prompt flow");

    leak_client(cx, &view);
}

/// Piece 10 step 4b: a failed resume keeps the draft in the textarea and
/// the session idle; no prompt goes out.
#[gpui_kit::test]
async fn a_failed_resume_keeps_the_draft(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-resume-fail.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&rec);
    let client = spawn_fake_sidebar_server(rec.display().to_string().as_str(), Some("no log for this session"), true);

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

    pump_view_until(cx, &view, "the startup session/list answer", |v| {
        v.rows.iter().any(|r| r.id == "sess-loaded")
    });
    cx.update(|app| {
        view.update(app, |v, cx| v.open_session("sess-loaded", cx));
    });
    pump_view_until(cx, &view, "the session/events answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.loaded)
    });

    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            // Type the message, then send what Enter would send.
            v.textarea.update(cx, |t, cx| t.set_value("keep me", window, cx));
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            v.send(&text, window, cx);
        });
    })
    .unwrap();
    pump_view_until(cx, &view, "the failed resume answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.notice.is_some() && !c.running)
    });

    let (draft, notice, resumed, running) = cx.update(|app| {
        view.update(app, |v, cx| {
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            let c = v.sessions.get("sess-loaded").expect("sess-loaded");
            (text, c.notice.clone(), c.resumed, c.running)
        })
    });
    assert_eq!(
        notice.as_deref(),
        Some("Could not resume the session: no log for this session"),
        "the failed resume did not surface its notice: {notice:?}"
    );
    assert_eq!(draft, "keep me", "the failed resume lost the draft");
    assert!(!resumed && !running, "the session did not stay idle after the failed resume");

    let frames = std::fs::read_to_string(&rec).expect("the record file");
    assert_eq!(frames.matches("session/resume").count(), 1, "the resume went out twice");
    assert!(
        !frames.contains("session/prompt"),
        "a prompt went out after the failed resume: {frames}"
    );

    leak_client(cx, &view);
}

/// Piece 10 step 4b: "New session" plus the first message: the row appears
/// in the sidebar exactly once, after the turn-end list refresh brings it
/// back from the server.
#[gpui_kit::test]
async fn a_new_session_appears_once_in_the_list_after_its_first_message(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-new-session.txt",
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

    pump_view_until(cx, &view, "the startup session/list answer", |v| {
        v.rows.iter().any(|r| r.id == "sess-loaded")
    });

    let c_id = cx.update(|app| {
        view.update(app, |v, cx| {
            v.new_session(cx);
            v.active.clone().expect("the new session is active")
        })
    });

    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            // Type the message, then send what Enter would send.
            v.textarea.update(cx, |t, cx| t.set_value("hola", window, cx));
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            v.send(&text, window, cx);
        });
    })
    .unwrap();
    // The prompt's turn end sends a session.status idle notification, which
    // refreshes the list (the first `request/header` refreshes it while the
    // turn runs): the server has now seen the session and lists it.
    pump_view_until(cx, &view, "the refreshed list", |v| {
        v.rows.iter().any(|r| r.id == c_id)
    });

    let rows = cx.update(|app| {
        view.update(app, |v, _| v.rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>())
    });
    assert_eq!(
        rows.iter().filter(|id| **id == c_id).count(),
        1,
        "the new session's row appears more than once: {rows:?}"
    );
    assert_eq!(rows.len(), 2, "the list lost or duplicated rows: {rows:?}");

    leak_client(cx, &view);
}

/// Dock-polish task STEP 2: the turn refresh goes out at the first
/// `request/header` of the turn, not at `step/start`; and when the list
/// answer keeps missing the running session, the window asks again at the
/// next `step/start` — at most 3 times per turn. The fake server answers
/// the prompt with OK and sends `step/start` only (the test injects
/// `request/header`), and every list answer leaves out the excluded
/// session, so the turn stays open and each answer misses it.
#[gpui_kit::test]
async fn the_list_refresh_goes_out_at_request_header_and_retries_at_step_start(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-refresh-retry.txt",
        std::process::id()
    ));
    let excl = rec.clone().with_extension("excl");
    let _ = std::fs::remove_file(&rec);
    let _ = std::fs::remove_file(&excl);
    // The fake server: prompts answer OK and send `step/start` only; every
    // list answer leaves out the session named in the exclusion file.
    let script = r#"REC='__REC__'
EXCL='__EXCL__'
while read -r line; do
  printf '%s\n' "$line" >> "$REC"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *initialize*)
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"ok\":true}}"
      ;;
    *session/list*)
      excl=$(cat "$EXCL" 2>/dev/null)
      items=''
      for sid in $(grep -o '"sessionId":"[^"]*"' "$REC" | cut -d'"' -f4 | sort -u) sess-loaded; do
        if [ "$sid" = "$excl" ]; then continue; fi
        if [ -n "$items" ]; then items="$items,"; fi
        items="$items{\"sessionId\":\"$sid\",\"title\":\"Session\",\"cwd\":\"/tmp/dsh-layout-test\",\"updatedAt\":0}"
      done
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"items\":[$items]}}"
      ;;
    *session/prompt*)
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"ok\":true}}"
      sid=$(printf '%s' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"method\":\"session.event\",\"params\":{\"sessionId\":\"$sid\",\"event\":{\"type\":\"step/start\",\"seq\":1,\"time\":0,\"data\":{\"turn\":1,\"step\":1}}}}"
      ;;
    *)
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"ok\":true}}"
      ;;
  esac
done"#
        .replace("__REC__", rec.display().to_string().as_str())
        .replace("__EXCL__", excl.display().to_string().as_str());
    let opts = ClientOpts {
        // The fake server never touches the directory; /tmp always exists.
        cwd: "/tmp".into(),
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: "xhigh".into(),
        max_tokens: 8192,
    };
    let client = Client::spawn_with("/bin/sh", &["-c", &script], &opts)
        .expect("spawn the fake sidebar server");
    let asks = || {
        std::fs::read_to_string(&rec)
            .map(|s| s.lines().filter(|l| l.contains("\"session/list\"")).count())
            .unwrap_or(0)
    };

    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, Some(client), CWD.into(), probe()))
    })
    .await;

    // The startup list and the new session's list: the two asks before the
    // turn. From the prompt on, every answer leaves the session out.
    pump_view_until(cx, &view, "the startup session/list answer", |v| {
        v.rows.iter().any(|r| r.id == "sess-loaded")
    });
    let c_id = cx.update(|app| {
        view.update(app, |v, cx| {
            v.new_session(cx);
            v.active.clone().expect("the new session is active")
        })
    });
    std::fs::write(&excl, &c_id).expect("write the exclusion file");

    // Inject a `session.event` notification for the new session, like the
    // client's reader thread does.
    let inject = |cx: &mut TestAppContext, event_type: &str| {
        cx.update(|app| {
            view.update(app, |v, cx| {
                v.on_server_msg(
                    ServerMsg::Notification {
                        method: "session.event".into(),
                        params: serde_json::json!({ "sessionId": c_id, "event": {
                            "type": event_type,
                            "seq": 1,
                            "time": "2026-12-22T00:00:00Z",
                            "data": { "turn": 1, "step": 1 }
                        } }),
                    },
                    cx,
                );
            })
        });
    };

    // The prompt goes out; the fake server answers OK and sends
    // `step/start` only. The state's step counter proves the event landed.
    cx.update_window(handle, |_, window, cx| {
        let view = view.clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("hola", window, cx));
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            v.send(&text, window, cx);
        });
    })
    .unwrap();
    pump_view_until(cx, &view, "the prompt's step/start", |v| {
        v.sessions.get(&c_id).map(|c| c.state.step) == Some(1)
    });
    assert_eq!(
        asks(),
        2,
        "`step/start` alone must not refresh the list — asks so far: {}",
        asks()
    );

    // The `request/header` is what asks: ask #3. The answer misses the
    // session, so the session is marked missing.
    inject(cx, "request/header");
    pump_view_until(cx, &view, "the request/header refresh", |v| {
        v.sessions.get(&c_id).map(|c| c.turn_list_missing) == Some(true)
    });
    assert_eq!(asks(), 3, "the request/header refresh must ask once");

    // Two `step/start` retries (asks #4 and #5): the answer still misses
    // the session after each.
    inject(cx, "step/start");
    pump_view_until(cx, &view, "the first step/start retry", |v| {
        v.sessions.get(&c_id).map(|c| c.turn_list_missing) == Some(true)
    });
    assert_eq!(asks(), 4, "the first step/start retry must ask");
    inject(cx, "step/start");
    pump_view_until(cx, &view, "the second step/start retry", |v| {
        v.sessions.get(&c_id).map(|c| c.turn_list_missing) == Some(true)
    });
    assert_eq!(asks(), 5, "the second step/start retry must ask");

    // A third `step/start`: the turn's three asks are spent — no more.
    inject(cx, "step/start");
    for _ in 0..5 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        asks(),
        5,
        "the turn must not ask more than {} times",
        crate::MAX_TURN_LIST_ASKS
    );
    leak_client(cx, &view);
}

/// Status strip task STEP 4: a running new session is a running row before
/// its turn ends. The list refreshes at the first `request/header` of every
/// turn too (correction 1a, dock-polish task STEP 2), so the row appears
/// while the turn runs — exactly once — with its live step count and time. The fake server keeps the turn
/// open: the prompt answers OK but sends no idle, so no turn-end refresh can
/// be what brings the row.
#[gpui_kit::test]
async fn a_running_new_session_is_a_running_row_before_its_turn_ends(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-running-new.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&rec);
    let client = spawn_fake_sidebar_server(
        rec.display().to_string().as_str(),
        None,
        false,
    );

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

    pump_view_until(cx, &view, "the startup session/list answer", |v| {
        v.rows.iter().any(|r| r.id == "sess-loaded")
    });

    let c_id = cx.update(|app| {
        view.update(app, |v, cx| {
            v.new_session(cx);
            v.active.clone().expect("the new session is active")
        })
    });

    // The session's task list before the prompt goes out: the live step
    // count the row reads ("TASK 2/3" — one done, one in progress, one
    // pending, none numbered).
    let event = serde_json::json!({
        "type": "tool/call",
        "seq": 1,
        "time": "2026-12-22T00:00:00Z",
        "data": {
            "callId": "call-1",
            "name": "todo_write",
            "arguments": {
                "todos": [
                    { "content": "first step", "status": "completed" },
                    { "content": "second step", "status": "in_progress" },
                    { "content": "third step", "status": "pending" }
                ]
            }
        }
    });
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(
                ServerMsg::Notification {
                    method: "session.event".into(),
                    params: serde_json::json!({ "sessionId": c_id, "event": event }),
                },
                cx,
            );
        })
    });

    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            // Type the message, then send what Enter would send.
            v.textarea.update(cx, |t, cx| t.set_value("hola", window, cx));
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            v.send(&text, window, cx);
        });
    })
    .unwrap();
    // The turn-start list refresh brings the session back while it still
    // runs: no idle has come, so the row is a running row.
    pump_view_until(cx, &view, "the turn-start list refresh", |v| {
        v.rows.iter().any(|r| r.id == c_id)
    });

    let (row_count, row_running, step_text, elapsed) = cx.update(|app| {
        view.update(app, |v, _| {
            let row_count = v.rows.iter().filter(|r| r.id == c_id).count();
            let row_running = v
                .rows
                .iter()
                .find(|r| r.id == c_id)
                .map(|r| (r.running, v.sessions.contains_key(&r.id)));
            let live = v.sessions.get(&c_id).map(|chat| {
                let todos = chat.state.todos.clone().unwrap_or_default();
                let count = step_count(&todos, chat.state.todos_stale);
                (
                    count
                        .as_ref()
                        .map(|c| format!("{} {}/{}", c.word, c.current, c.total)),
                    elapsed_label(chat.started),
                )
            });
            (
                row_count,
                row_running,
                live.as_ref().and_then(|l| l.0.clone()),
                live.as_ref().and_then(|l| l.1.clone()),
            )
        })
    });
    assert_eq!(
        row_count, 1,
        "the running session's row appears {row_count} times"
    );
    assert_eq!(
        row_running,
        Some((true, true)),
        "the new session is not a running row with a live session before its turn ends"
    );
    assert_eq!(
        step_text.as_deref(),
        Some("TASK 2/3"),
        "the row's live step count is wrong: {step_text:?}"
    );
    assert!(
        elapsed.is_some(),
        "the running row has no live time before its turn ends"
    );

    // Correction 1b: the row's time left is computed for the row's own
    // session — the per-session eta_frozen, not one field for the view.
    let eta = cx.update(|app| {
        view.update(app, |v, _| v.session_eta_text(&c_id))
    });
    assert!(
        eta.as_deref().is_some_and(|t| t.ends_with("left")),
        "the running row's own session has no time left: {eta:?}"
    );

    leak_client(cx, &view);
}

/// Piece 10 step 4b: an approval request for a session that is not on
/// screen sets that row's dot; the session on screen stays untouched.
#[gpui_kit::test]
async fn an_approval_in_a_hidden_session_sets_its_dot(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // The list brings one row for the hidden session; the view keeps its
    // first session on screen.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_list_response(
                Some(serde_json::json!({ "items": [
                    {
                        "sessionId": "session-b",
                        "title": "Hidden",
                        "cwd": "/tmp/dsh-layout-test",
                        "updatedAt": 0
                    }
                ] })),
                cx,
                None,
            );
        })
    });

    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(
                ServerMsg::Request {
                    id: 7,
                    method: "approval/request".into(),
                    params: serde_json::json!({
                        "sessionId": "session-b",
                        "toolName": "bash",
                        "target": "ls",
                        "mode": "danger-full-access",
                    }),
                },
                cx,
            );
        })
    });

    let (row_dot, hidden_waiting, active_clean) = cx.update(|app| {
        view.update(app, |v, _| {
            let row = v.rows.iter().find(|r| r.id == "session-b").expect("the row");
            let hidden = v.sessions.get("session-b").expect("hidden session");
            let active = v.active_chat().expect("active session");
            (
                row.waiting_approval,
                hidden.state.waiting_for_approval(),
                !active.state.waiting_for_approval(),
            )
        })
    });
    assert!(row_dot, "the hidden session's row has no approval dot");
    assert!(hidden_waiting, "the hidden session has no pending approval");
    assert!(active_clean, "the session on screen picked up the approval");
}

/// Piece 10 step 6: a new session inherits the folder of the session on
/// screen when no folder is pinned; the first session starts with the
/// view's default effort and no folder until the folder control picks one.
/// Settings task part 1: the effort no longer comes from the session on
/// screen — the new session takes the settings effort instead.
#[gpui_kit::test]
async fn a_new_session_inherits_folder_and_effort(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // The first session starts with the view's default effort, no folder.
    let (first_effort, first_folder) = cx.update(|app| {
        let view = view.clone();
        view.update(app, |v, _| {
            let active = v.active.clone().expect("the first session");
            let chat = v.sessions.get(&active).expect("the active chat");
            (chat.effort.clone(), chat.folder.clone())
        })
    });
    assert_eq!(first_effort, crate::DEFAULT_NEW_SESSION_EFFORT);
    assert_eq!(
        first_folder, None,
        "the first session starts without a folder"
    );

    // The session on screen takes a folder and an effort; the next session
    // inherits the folder, but takes the effort from the settings — not from
    // the session on screen.
    cx.update(|app| {
        let view = view.clone();
        view.update(app, |v, cx| {
            let active = v.active.clone().expect("the first session");
            let chat = v.sessions.get_mut(&active).expect("the active chat");
            chat.folder = Some("/tmp/inherited".into());
            chat.effort = "xhigh".into();
            v.new_session(cx);
        });
    });

    let (folder, effort) = cx.update(|app| {
        let view = view.clone();
        view.update(app, |v, _| {
            let active = v.active.clone().expect("a session on screen");
            let chat = v.sessions.get(&active).expect("the active chat");
            (chat.folder.clone(), chat.effort.clone())
        })
    });
    assert_eq!(folder.as_deref(), Some("/tmp/inherited"));
    // Settings task part 1: the effort no longer comes from the session on
    // screen — the new session takes the settings effort (the view default),
    // not the `xhigh` the session on screen was set to. Rustia (Juan
    // 2026-12-24): the default is `DEFAULT_NEW_SESSION_EFFORT` (low today).
    assert_eq!(effort, crate::DEFAULT_NEW_SESSION_EFFORT);
}

/// Piece 10 step 6: a loaded session takes its folder from the sidebar row
/// — the log's header carries it — and the folder locks once the session
/// has messages, because the server records the folder on the first prompt.
/// Piece 10 step 6b: after the lock the composer card still renders, and
/// its folder label names the session's folder.
#[gpui_kit::test]
async fn the_folder_comes_from_the_row_and_locks_with_the_first_message(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let label_out: Rc<RefCell<Option<TextProbe>>> = Rc::new(RefCell::new(None));
    let out = label_out.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            *out.borrow_mut() = Some(view.text_probe.clone());
            view
        })
    })
    .await;

    cx.update(|app| {
        let view = view.clone();
        view.update(app, |v, cx| {
            v.rows.push(SessionRow {
                id: "sess-loaded".into(),
                label: "Session".into(),
                cwd: "/tmp/from-row".into(),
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
            v.open_session("sess-loaded", cx);
        });
    });

    let (folder, state_cwd, items) = cx.update(|app| {
        let view = view.clone();
        view.update(app, |v, _| {
            let chat = v.sessions.get("sess-loaded").expect("the loaded session");
            (
                chat.folder.clone(),
                chat.state.cwd.to_string(),
                chat.state.items.len(),
            )
        })
    });
    assert_eq!(folder.as_deref(), Some("/tmp/from-row"));
    assert_eq!(
        state_cwd, "/tmp/from-row",
        "the transcript did not follow the row's folder"
    );
    assert_eq!(items, 0, "a freshly opened session starts empty");

    // The session's first message: the folder locks with it.
    cx.update(|app| {
        let view = view.clone();
        view.update(app, |v, _| {
            let state = v.active_state_mut().expect("the active state");
            state.apply(crate::state::AppMsg::Event(serde_json::json!({
                "type": "user/message",
                "seq": 1,
                "time": "2026-12-18T00:00:00Z",
                "data": {
                    "turn": 1,
                    "step": 1,
                    "source": { "kind": "user" },
                    "content": [ { "type": "text", "text": "hi" } ]
                }
            })));
        });
    });

    let items = cx.update(|app| {
        let view = view.clone();
        view.update(app, |v, _| {
            v.sessions
                .get("sess-loaded")
                .expect("the loaded session")
                .state
                .items
                .len()
        })
    });
    assert_eq!(items, 1, "the user message did not fold into the session");

    // The locked composer card still renders inside the window, and its
    // folder label now names the session's folder.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let composer = bounds
        .get("composer")
        .cloned()
        .expect("no composer bounds after the first message");
    assert!(
        composer.origin.x + composer.size.width <= px(WIDTH)
            && composer.origin.y + composer.size.height <= px(HEIGHT),
        "the locked composer card is outside the window: {composer:?}"
    );
    drop(bounds);
    let labels = label_out
        .borrow()
        .clone()
        .expect("the view was never built");
    assert_eq!(
        labels.borrow().get("folder-label").map(String::as_str),
        Some("from-row"),
        "the folder control did not show the session's folder after the lock"
    );
}

/// `/compact` in a session with no messages answers "Nothing to compact yet"
/// without a round trip to the engine: the session never goes running and no
/// request is in flight.
#[gpui_kit::test]
async fn a_compact_in_a_session_with_no_messages_says_there_is_nothing_to_compact(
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
            v.textarea.update(cx, |t, cx| t.set_value("/compact", window, cx));
            v.send("/compact", window, cx);
        });
    })
    .unwrap();

    let (notice, running, pending) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.active_chat().expect("the session");
            (
                last_notice_of(&chat.state.items),
                chat.running,
                !v.pending_requests.is_empty(),
            )
        })
    });
    assert_eq!(notice.as_deref(), Some("Nothing to compact yet"));
    assert!(
        !running,
        "an empty session went to the engine to compact"
    );
    assert!(
        !pending,
        "an empty session made a request to compact"
    );
}

/// The engine's "done" answer shows one muted line with the token counts and
/// moves the context figure to the compacted size.
#[gpui_kit::test]
async fn a_compact_that_succeeds_reports_the_tokens_and_updates_the_context_figure(
    cx: &mut TestAppContext,
) {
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

    let active =
        cx.update(|app| view.update(app, |v, _| v.active.clone().expect("a session")));

    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_compact_response(
                &active,
                Some(serde_json::json!({
                    "outcome": "done",
                    "tokensBefore": 92300,
                    "tokensAfter": 21400,
                })),
                None,
                cx,
            );
        })
    });

    let (notice, context, running) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.sessions.get(&active).expect("the session");
            (
                last_notice_of(&chat.state.items),
                chat.state.context_tokens,
                chat.running,
            )
        })
    });
    assert_eq!(
        notice.as_deref(),
        Some("Compacted: 92,300 → 21,400 tokens")
    );
    assert_eq!(
        context,
        Some(21400),
        "the context figure did not follow the compaction"
    );
    assert!(!running, "the session is still marked running after the compact");
}

/// STEP 3: an engine answer flagged `"estimated": true` — a session without a
/// priced basis, whose figures come from the byte fallback — prefixes the
/// counts with "about": the figures are an estimate, not a measurement. The
/// plain "Compacted: X → Y tokens" form is the unflagged answer above.
#[gpui_kit::test]
async fn an_estimated_compact_says_about_the_tokens(
    cx: &mut TestAppContext,
) {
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

    let active =
        cx.update(|app| view.update(app, |v, _| v.active.clone().expect("a session")));

    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_compact_response(
                &active,
                Some(serde_json::json!({
                    "outcome": "done",
                    "tokensBefore": 92300,
                    "tokensAfter": 21400,
                    "estimated": true,
                })),
                None,
                cx,
            );
        })
    });

    let notice = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.sessions.get(&active).expect("the session");
            last_notice_of(&chat.state.items)
        })
    });
    assert_eq!(
        notice.as_deref(),
        Some("Compacted: about 92,300 → 21,400 tokens")
    );
}

/// The engine's "nothing" answer shows "Nothing to compact yet" and leaves the
/// context figure alone.
#[gpui_kit::test]
async fn a_compact_with_nothing_to_compact_says_so(cx: &mut TestAppContext) {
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

    let active =
        cx.update(|app| view.update(app, |v, _| v.active.clone().expect("a session")));

    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_compact_response(
                &active,
                Some(serde_json::json!({ "outcome": "nothing" })),
                None,
                cx,
            );
        })
    });

    let (notice, context) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.sessions.get(&active).expect("the session");
            (
                last_notice_of(&chat.state.items),
                chat.state.context_tokens,
            )
        })
    });
    assert_eq!(notice.as_deref(), Some("Nothing to compact yet"));
    assert_eq!(
        context, None,
        "the context figure moved on a no-op compact"
    );
}

/// A failed compact shows the reason, both for an outcome the engine marked
/// failed and for a transport error.
#[gpui_kit::test]
async fn a_compact_that_fails_shows_the_reason(cx: &mut TestAppContext) {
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

    let active =
        cx.update(|app| view.update(app, |v, _| v.active.clone().expect("a session")));

    // The engine answered, but the compact failed.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_compact_response(
                &active,
                Some(serde_json::json!({
                    "outcome": "failed",
                    "reason": "the model refused",
                })),
                None,
                cx,
            );
        })
    });
    let notice = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat()
                .and_then(|chat| last_notice_of(&chat.state.items))
        })
    });
    assert_eq!(
        notice.as_deref(),
        Some("Compact failed: the model refused")
    );

    // The transport failed: no result at all.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_compact_response(&active, None, Some("the server went away".into()), cx);
        })
    });
    let notice = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat()
                .and_then(|chat| last_notice_of(&chat.state.items))
        })
    });
    assert_eq!(
        notice.as_deref(),
        Some("Compact failed: the server went away")
    );
}

/// While a turn runs, `/compact` waits in the window's queue like a message;
/// when the turn ends (idle) it is recognised and dispatched as a compaction,
/// not as a prompt. A prompt clears the session's muted notice; a compaction
/// does not, which tells the two dispatches apart.
#[gpui_kit::test]
async fn a_compact_typed_while_a_turn_runs_waits_and_is_dispatched_on_idle(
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

    let active =
        cx.update(|app| view.update(app, |v, _| v.active.clone().expect("a session")));

    // The session has a conversation and a turn in flight.
    cx.update(|app| {
        view.update(app, |v, _| {
            if let Some(state) = v.active_state_mut() {
                state.items.push(Item {
                    kind: ItemKind::User,
                    text: "earlier work".into(),
                    tool: None,
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
            }
            if let Some(chat) = v.active_chat_mut() {
                chat.running = true;
                chat.started = Some(Instant::now());
                chat.notice = Some("marker".into());
            }
        })
    });

    // `/compact` while running waits in the queue.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("/compact", window, cx));
            v.send("/compact", window, cx);
        });
    })
    .unwrap();

    let queue = cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat().expect("the chat").queue.clone()
        })
    });
    assert_eq!(
        queue,
        vec!["/compact".to_string()],
        "/compact did not wait in the queue"
    );

    // The turn ends: the queue's head goes out.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(status_notification(&active, "idle"), cx);
        })
    });

    let (queue, running, notice) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.active_chat().expect("the chat");
            (chat.queue.clone(), chat.running, chat.notice.clone())
        })
    });
    assert!(
        queue.is_empty(),
        "the compact did not leave the queue on idle: {queue:?}"
    );
    assert!(running, "the compact did not go out on idle");
    assert_eq!(
        notice.as_deref(),
        Some("marker"),
        "the queued /compact was dispatched as a prompt, not a compaction"
    );
}

/// `/compact` is a command, not a task: it skips the wrong-folder warning a
/// normal message would meet. The text below names another repo, which a
/// prompt would be blocked on; as a `/compact` it goes straight to the
/// compaction.
#[gpui_kit::test]
async fn the_compact_command_skips_the_repo_warning(cx: &mut TestAppContext) {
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

    // The session has a folder, so a task naming another repo would warn.
    cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("a session");
            v.sessions.get_mut(&id).expect("the session").folder = Some(CWD.into());
        })
    });

    let text = "/compact Repo: /tmp/other-repo";
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value(text, window, cx));
            v.send(text, window, cx);
        });
    })
    .unwrap();

    let (warning, notice, queued) = cx.update(|app| {
        view.update(app, |v, _| {
            let chat = v.active_chat().expect("the session");
            (
                chat.repo_warning.clone(),
                last_notice_of(&chat.state.items),
                !chat.queue.is_empty(),
            )
        })
    });
    assert_eq!(
        warning, None,
        "/compact met the wrong-folder warning instead of compacting"
    );
    assert!(
        !queued,
        "/compact was held back instead of compacting"
    );
    assert_eq!(notice.as_deref(), Some("Nothing to compact yet"));
}

/// STEP 1, window half — Juan's case: the window restarted, an old session
/// was reopened from the sidebar, `/compact` typed. The loaded session is
/// not resumed yet, so the compact goes through the same path as a prompt:
/// `session/resume` first, the compact when the resume answers OK. A prompt
/// typed right after waits its turn — it does not overtake the compact — and
/// goes out after it, with no second resume.
#[gpui_kit::test]
async fn a_compact_in_a_loaded_session_resumes_first_then_compacts(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-compact-resume.txt",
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

    // The startup list brings the row for sess-loaded.
    pump_view_until(cx, &view, "the startup session/list answer", |v| {
        v.rows.iter().any(|r| r.id == "sess-loaded")
    });

    // Click the row: the log loads, the session is Loaded but not resumed.
    cx.update(|app| {
        view.update(app, |v, cx| v.open_session("sess-loaded", cx));
    });
    pump_view_until(cx, &view, "the session/events answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.loaded)
    });

    // The compact goes out like a prompt: the resume carries the command.
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("/compact keep the tests", window, cx));
            v.send("/compact keep the tests", window, cx);
        });
    })
    .unwrap();

    // While the resume is in flight the command stays in the composer, like
    // a prompt's draft (a failed resume keeps it exactly as typed). No answer
    // is pumped yet, so the state below is the resume-in-flight one.
    let (draft, running) = cx.update(|app| {
        view.update(app, |v, cx| {
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            let c = v.sessions.get("sess-loaded").expect("sess-loaded");
            (text, c.running)
        })
    });
    assert_eq!(
        draft, "/compact keep the tests",
        "the command did not stay in the composer while the resume ran"
    );
    assert!(running, "the compact did not hold the session running");

    // The prompt typed right after waits its turn: the resume is in flight,
    // so Enter does nothing and the text is not queued. Still no pump.
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("hola", window, cx));
            v.send("hola", window, cx);
        });
    })
    .unwrap();
    let (waiting_text, queued) = cx.update(|app| {
        view.update(app, |v, cx| {
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            let c = v.sessions.get("sess-loaded").expect("sess-loaded");
            (text, !c.queue.is_empty())
        })
    });
    assert_eq!(
        waiting_text, "hola",
        "the waiting prompt did not stay in the composer"
    );
    assert!(
        !queued,
        "the waiting prompt queued instead of waiting on the resume"
    );

    // The resume answers OK: the carried command dispatches as a compact,
    // and the compact's answer ends the run.
    pump_view_until(cx, &view, "the resume answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.resumed)
    });
    pump_view_until(cx, &view, "the compact answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| !c.running)
    });

    let frames = std::fs::read_to_string(&rec).expect("the record file");
    let pos = |m: &str| {
        frames
            .find(m)
            .unwrap_or_else(|| panic!("no {m} frame reached the server"))
    };
    let (events, resume, compact) =
        (pos("session/events"), pos("session/resume"), pos("session/compact"));
    assert!(
        events < resume && resume < compact,
        "the compact did not wait for the resume: events={events} resume={resume} compact={compact}"
    );
    assert_eq!(
        frames.matches("session/resume").count(),
        1,
        "the session resumed more than once"
    );
    assert_eq!(
        frames.matches("session/compact").count(),
        1,
        "the compact went out more than once"
    );
    assert!(
        !frames.contains("session/prompt"),
        "the waiting prompt went out before its turn: {frames}"
    );
    let compact_line = frames
        .lines()
        .find(|l| l.contains("session/compact"))
        .expect("the compact frame");
    assert!(
        compact_line.contains("keep the tests"),
        "the compact did not carry the instructions: {compact_line}"
    );
    let notice = cx.update(|app| {
        view.update(app, |v, _| {
            v.sessions
                .get("sess-loaded")
                .and_then(|c| last_notice_of(&c.state.items))
        })
    });
    assert_eq!(
        notice.as_deref(),
        Some("Compacted: 92,300 → 21,400 tokens"),
        "the compact's answer did not reach the transcript"
    );

    // The prompt that waited: the session is resumed now, so it goes out
    // after the compact — and no second resume happens.
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.send("hola", window, cx);
        });
    })
    .unwrap();
    pump_view_until(cx, &view, "the prompt answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.resumed && !c.running)
    });

    let frames = std::fs::read_to_string(&rec).expect("the record file");
    let pos = |m: &str| {
        frames
            .find(m)
            .unwrap_or_else(|| panic!("no {m} frame reached the server"))
    };
    let (resume, compact, prompt) = (
        pos("session/resume"),
        pos("session/compact"),
        pos("session/prompt"),
    );
    assert!(
        compact < prompt,
        "the prompt overtook the compact: compact={compact} prompt={prompt}"
    );
    assert!(
        resume < compact,
        "the resume did not lead the compact: resume={resume} compact={compact}"
    );
    assert_eq!(
        frames.matches("session/prompt").count(),
        1,
        "the prompt went out twice: {frames}"
    );
    assert_eq!(
        frames.matches("session/resume").count(),
        1,
        "the session resumed twice: {frames}"
    );

    leak_client(cx, &view);
}

/// The same path without preserve text: `/compact` alone in a loaded session
/// still resumes first, and the compact frame carries no instructions.
#[gpui_kit::test]
async fn a_bare_compact_in_a_loaded_session_resumes_first(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-compact-bare.txt",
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

    pump_view_until(cx, &view, "the startup session/list answer", |v| {
        v.rows.iter().any(|r| r.id == "sess-loaded")
    });
    cx.update(|app| {
        view.update(app, |v, cx| v.open_session("sess-loaded", cx));
    });
    pump_view_until(cx, &view, "the session/events answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.loaded)
    });

    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("/compact", window, cx));
            v.send("/compact", window, cx);
        });
    })
    .unwrap();

    pump_view_until(cx, &view, "the resume answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.resumed)
    });
    pump_view_until(cx, &view, "the compact answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| !c.running)
    });

    let frames = std::fs::read_to_string(&rec).expect("the record file");
    let pos = |m: &str| {
        frames
            .find(m)
            .unwrap_or_else(|| panic!("no {m} frame reached the server"))
    };
    let (resume, compact) = (pos("session/resume"), pos("session/compact"));
    assert!(
        resume < compact,
        "the compact did not wait for the resume: resume={resume} compact={compact}"
    );
    assert_eq!(
        frames.matches("session/resume").count(),
        1,
        "the session resumed more than once"
    );
    assert_eq!(
        frames.matches("session/compact").count(),
        1,
        "the compact went out more than once"
    );
    let compact_line = frames
        .lines()
        .find(|l| l.contains("session/compact"))
        .expect("the compact frame");
    assert!(
        !compact_line.contains("instructions"),
        "the bare compact carried instructions: {compact_line}"
    );

    leak_client(cx, &view);
}

/// Waking a session must not erase what the user typed (case a): the CONTEXT
/// detail's button on a `Loaded` session that is not resumed yet — the compact
/// rides the resume. The typed text in the box is the user's, not the button's:
/// when the resume answers OK the text stays in the box, the session's draft
/// stays, and `session/compact` goes out.
#[gpui_kit::test]
async fn the_button_compact_keeps_the_typed_text_when_the_resume_answers_ok(
    cx: &mut TestAppContext,
) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-button-resume.txt",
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

    // The startup list brings the row for sess-loaded.
    pump_view_until(cx, &view, "the startup session/list answer", |v| {
        v.rows.iter().any(|r| r.id == "sess-loaded")
    });

    // Click the row: the log loads, the session is Loaded but not resumed.
    cx.update(|app| {
        view.update(app, |v, cx| v.open_session("sess-loaded", cx));
    });
    pump_view_until(cx, &view, "the session/events answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.loaded)
    });

    // The user's text in the box, then the CONTEXT detail's button.
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("my draft", window, cx));
            if let Some(chat) = v.sessions.get_mut("sess-loaded") {
                chat.draft = "my draft".to_string();
            }
            let session_id = "sess-loaded".to_string();
            v.send_compact(&session_id, None, true, window, cx);
        });
    })
    .unwrap();

    // The resume answers OK: the compact rides it and goes out; the text in
    // the box is not the button's, so it stays.
    pump_view_until(cx, &view, "the resume answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.resumed)
    });
    pump_view_until(cx, &view, "the compact answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| !c.running)
    });

    let (draft_text, chat_draft, frames) = cx.update(|app| {
        view.update(app, |v, cx| {
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            let draft = v
                .sessions
                .get("sess-loaded")
                .map(|c| c.draft.clone())
                .unwrap_or_default();
            (text, draft, std::fs::read_to_string(&rec).expect("the record file"))
        })
    });
    assert_eq!(
        draft_text, "my draft",
        "the resume OK erased the text the user typed"
    );
    assert_eq!(
        chat_draft, "my draft",
        "the resume OK emptied the session's draft"
    );
    assert!(
        frames.contains("session/compact"),
        "the compact did not go out with the resume: {frames}"
    );
    assert_eq!(
        frames.matches("session/resume").count(),
        1,
        "the session resumed more than once"
    );

    leak_client(cx, &view);
}

/// Waking a session must not erase what the user typed (case b): the user
/// sends in session A (a `Loaded` session whose resume is in flight), switches
/// to session B and types there. The box is shared: when A's resume answers
/// OK, B's text stays in the box, A's draft empties, and A's prompt goes out.
#[gpui_kit::test]
async fn another_sessions_text_survives_a_background_resume_ok(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-switch-resume.txt",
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

    // The startup list brings the row for sess-loaded.
    pump_view_until(cx, &view, "the startup session/list answer", |v| {
        v.rows.iter().any(|r| r.id == "sess-loaded")
    });

    // Click the row (session A): the log loads, not resumed yet.
    cx.update(|app| {
        view.update(app, |v, cx| v.open_session("sess-loaded", cx));
    });
    pump_view_until(cx, &view, "the session/events answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.loaded)
    });

    // The user sends in A: the resume goes out, the text stays in the box
    // until the resume answers OK. Nothing drives the executor from here to
    // the typing below, so the resume stays in flight — the fake server's
    // answer is only read once a pump runs, and the first pump is after the
    // text for B is in the box.
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("hola", window, cx));
            v.send("hola", window, cx);
        });
    })
    .unwrap();

    // Switch to B: `activate` carries A's draft back and its deferred
    // composer write lands within this update, so the box now holds B's
    // (empty) draft and B is the active session. A's resume is still in
    // flight — unanswered, because no pump has run since the send.
    cx.update(|app| {
        view.update(app, |v, cx| v.open_session("session-b", cx));
    });

    // The user types in B while A's resume is in flight.
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("text for B", window, cx));
        });
    })
    .unwrap();

    // A's resume answers OK: A's prompt goes out, the box keeps B's text.
    pump_view_until(cx, &view, "the resume answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| c.resumed)
    });
    // The prompt's answer and the idle status close A's turn.
    pump_view_until(cx, &view, "the prompt answer", |v| {
        v.sessions
            .get("sess-loaded")
            .is_some_and(|c| !c.running)
    });

    let (box_text, a_draft, frames) = cx.update(|app| {
        view.update(app, |v, cx| {
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            let draft = v
                .sessions
                .get("sess-loaded")
                .map(|c| c.draft.clone())
                .unwrap_or_default();
            (text, draft, std::fs::read_to_string(&rec).expect("the record file"))
        })
    });
    assert_eq!(
        box_text, "text for B",
        "the resume of another session erased the text in the box"
    );
    assert_eq!(
        a_draft, "",
        "the resumed session kept a draft the resume already sent"
    );
    let prompt_line = frames
        .lines()
        .find(|l| l.contains("session/prompt"))
        .expect("no session/prompt frame reached the server");
    assert!(
        prompt_line.contains("\"sessionId\":\"sess-loaded\"")
            && prompt_line.contains("\"text\":\"hola\""),
        "A's prompt did not go out with its text: {prompt_line}"
    );

    leak_client(cx, &view);
}

/// The 2026-12-26 repair (point 3): a turn that starts 10 s after the
/// last answer of the turn before is Alive, not Dead — `restart_pulse`
/// clears the old answer, and the age of "no answer" counts from the new
/// start time while there is none.
#[gpui_kit::test]
async fn a_new_turn_ten_seconds_after_the_last_answer_is_alive(cx: &mut TestAppContext) {
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), probe()))
    })
    .await;
    view.update(cx, |v, cx| {
        if let Some(chat) = v.active_chat_mut() {
            chat.running = true;
        }
        // The turn before answered ten seconds ago.
        v.pulse_answer = Some((
            crate::pulse::PulseAnswer {
                running: true,
                phase: "model".to_string(),
                phase_ms: 4000,
                detail: String::new(),
                quiet_ms: 0,
                worker_alive: true,
            },
            Instant::now() - Duration::from_secs(10),
        ));
        v.pulse_started = None;
        // Without the repair the old answer's age says Dead: this is the
        // trap the restart must clear.
        assert_eq!(
            v.pulse_state(),
            crate::pulse::LampState::Dead(crate::pulse::DeadReason::NoAnswer)
        );
        // The new turn starts: the cycle restarts, the old answer goes.
        v.restart_pulse(cx);
        assert_eq!(v.pulse_state(), crate::pulse::LampState::Alive);
    });
}

/// The 2026-12-26 repair (point 3): after a change to another running
/// session it asks again — `activate` ends with `restart_pulse`, and the
/// session that runs gets a `session/pulse` ask at once. The fake server
/// logs every request it reads and answers nothing.
#[gpui_kit::test]
async fn a_change_to_another_running_session_asks_again(cx: &mut TestAppContext) {
    let log =
        std::env::temp_dir().join(format!("dsh-lamp-ask-test-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&log);
    let opts = ClientOpts {
        cwd: "/tmp".into(),
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: "xhigh".into(),
        max_tokens: 8192,
    };
    let client = Client::spawn_with(
        "/bin/sh",
        &[
            "-c",
            &format!(
                "while read line; do printf '%s\\n' \"$line\" >> '{}'; done",
                log.display()
            ),
        ],
        &opts,
    )
    .expect("spawn fake server");

    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, Some(client), CWD.into(), probe()))
    })
    .await;

    let second = "lamp-session-b".to_string();
    view.update(cx, |v, _cx| {
        // The session on screen stops running; the second one runs.
        if let Some(chat) = v.active_chat_mut() {
            chat.running = false;
        }
        v.sessions.insert(
            second.clone(),
            crate::SessionChat::new(
                crate::state::ChatState::new(CWD),
                crate::SessionKind::Created,
                Some(CWD.to_string()),
                "xhigh".to_string(),
            ),
        );
        if let Some(chat) = v.sessions.get_mut(&second) {
            chat.running = true;
        }
    });
    view.update(cx, |v, cx| v.activate(&second, cx));

    // The ask for the new session leaves at once: the fake server logs it.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut asked = false;
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&log) {
            asked = text
                .lines()
                .any(|line| line.contains("session/pulse") && line.contains(&second));
        }
        if asked {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        asked,
        "the change to the running session never asked session/pulse"
    );
    let _ = std::fs::remove_file(&log);
    leak_client(cx, &view);
}

/// The 2026-12-26 repair (points 4 and 5): with a request that never
/// gets an answer the state is Dead after 6 s — `pulse_wake` notes the
/// state on every wake — and exactly one notification goes out, not two.
/// The fake server reads every line and answers nothing: the hung engine.
#[gpui_kit::test]
async fn a_request_that_never_gets_an_answer_goes_dead_once(cx: &mut TestAppContext) {
    crate::TEST_NOTIFY_KINDS.lock().unwrap().clear();
    let opts = ClientOpts {
        cwd: "/tmp".into(),
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: "xhigh".into(),
        max_tokens: 8192,
    };
    let client = Client::spawn_with("/bin/sh", &["-c", "while read line; do :; done"], &opts)
        .expect("spawn fake server");

    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, Some(client), CWD.into(), probe()))
    })
    .await;

    view.update(cx, |v, cx| {
        if let Some(chat) = v.active_chat_mut() {
            chat.running = true;
        }
        // The ask leaves now; no answer ever comes.
        v.restart_pulse(cx);
    });

    // The test waits for the state, never for a fixed time: the lamp goes
    // Dead when the age of "no answer" passes the stale window.
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let state = view.update(cx, |v, _cx| v.pulse_state());
        if state == crate::pulse::LampState::Dead(crate::pulse::DeadReason::NoAnswer) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the lamp never went Dead for the request that never answered"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Every wake notes the state; the Dead notification goes out once.
    let mut lamp_deads = |view: &Entity<ChatView>| {
        view.update(cx, |v, cx| {
            let generation = v.pulse_generation;
            assert!(
                v.pulse_wake(generation, cx),
                "the current generation's wake must keep the loop"
            );
        });
        crate::TEST_NOTIFY_KINDS
            .lock()
            .unwrap()
            .iter()
            .filter(|kind| **kind == "lamp-dead")
            .count()
    };
    let after_first = lamp_deads(&view);
    assert_eq!(
        after_first, 1,
        "the Dead lamp notified {after_first} times, the task says once"
    );
    // A second wake: the state did not change, no second notification.
    let after_second = lamp_deads(&view);
    assert_eq!(
        after_second, 1,
        "the Dead lamp notified {after_second} times across two wakes, the task says once"
    );
    leak_client(cx, &view);
}
