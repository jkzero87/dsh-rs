//! Close-card tests (Juan 2026-12-31): the confirmation card over the
//! window — one running task shows its title, Cancel keeps everything,
//! "Close, keep the model" closes and runs no script, "Stop the model and
//! close" runs the stop script once and closes after it (a failing script
//! keeps the window open with its error) — and the cut turn's line: a
//! "stdin closed: ..." turn ends says "Rustia was closed during this
//! task." with a "Continue" button on the last turn only, and a click
//! sends the continue message once.
//!
//! The model scripts are the fake folder's (the model control tests'
//! pattern): the home override points `model_control` at them, so no real
//! script ever runs. The home-override lock is the agents change's: the
//! override is global, so one test's folder never meets another's.

use super::*;

use crate::model_control::AgentsHomeLock;

/// A fake home folder for the close-card tests: `bin/chao` appends one
/// line to `order` and exits 0. `broken` true leaves the script without
/// the exec bit — the stop's spawn fails, and the card keeps the window
/// open with the error. Hands back the folder and the order file.
fn fake_close_home(name: &str, broken: bool) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "dsh-rs-close-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(dir.join("bin")).expect("the fake bin is made");
    let order = dir.join("order");
    let chao = dir.join("bin/chao");
    std::fs::write(
        &chao,
        format!("#!/bin/sh\necho chao >> {}\n", order.display()),
    )
    .expect("the fake chao is written");
    let mut perms = std::fs::metadata(&chao)
        .expect("the fake chao's metadata")
        .permissions();
    perms.set_mode(if broken { 0o644 } else { 0o755 });
    std::fs::set_permissions(&chao, perms).expect("the exec bit is set");
    (dir, order)
}

/// Pump the executor until the window is gone, or panic after 10 s.
fn pump_until_window_gone(cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if !cx.windows().contains(&handle) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The model up: the card's model loaded, then.
fn model_up_status() -> crate::title_status::TitleStatus {
    crate::title_status::TitleStatus {
        git: None,
        gpus: Vec::new(),
        model: crate::title_status::ModelState::Up {
            model: "qwen4-35b".into(),
            engine: "Rust engine".into(),
            model_file: None,
            cards: None,
            context: None,
        },
        separate: false,
    }
}

/// The card's drawn texts, one per line, from the view's text probe.
fn close_card_text(view: &Entity<ChatView>, cx: &TestAppContext) -> String {
    cx.update(|app| {
        view.read_with(app, |v, _| {
            v.text_probe
                .borrow()
                .get("close-card-text")
                .cloned()
                .unwrap_or_default()
        })
    })
}

/// Test 1: nothing running and the model off — the window closes with no
/// card.
#[gpui_kit::test]
async fn the_close_with_nothing_running_closes_at_once(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    let closed_at_once = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx| v.request_close(window, cx))
        })
        .unwrap();
    assert!(
        closed_at_once,
        "the window must close at once: no task runs and the model is off"
    );
    let card_stands = cx.update(|app| view.read_with(app, |v, _| v.close_card.is_some()));
    assert!(!card_stands, "no card may stand when the window closes at once");
    cx.run_until_parked();
    assert!(
        !cx.windows().contains(&handle),
        "the window is still open after the close"
    );
}

/// Test 2, part 1: a running task — the card shows its title, and Cancel
/// keeps everything: the window, the session and its running turn.
#[gpui_kit::test]
async fn the_close_card_shows_the_task_and_cancel_keeps_everything(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_close_home("cancel", false);
    let _home = crate::model_control::HomeOverride::set(&dir);
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    // One running task with a row label — the card's title source.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("the active session");
            v.rows.push(SessionRow {
                id: id.clone(),
                label: "Window: useful sidebar rows".into(),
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
            if let Some(chat) = v.sessions.get_mut(&id) {
                chat.running = true;
            }
            cx.notify();
        })
    });
    // The close asks: the card stands over the running task.
    let shown = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx| v.request_close(window, cx))
        })
        .unwrap();
    assert!(!shown, "a running task must raise the card, not close at once");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let text = close_card_text(&view, cx);
    assert!(
        text.contains("Close Rustia?"),
        "the card's title is missing: {text}"
    );
    assert!(
        text.contains("This stops 1 task(s):"),
        "the task count line is missing: {text}"
    );
    assert!(
        text.contains("Useful sidebar rows"),
        "the task's title is missing: {text}"
    );
    // Cancel keeps everything: the card goes, the window stays, the turn
    // still runs.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("close-card-cancel", cx);
    })
    .unwrap();
    let card_gone = cx.update(|app| view.read_with(app, |v, _| v.close_card.is_none()));
    assert!(card_gone, "Cancel must take the card down");
    let still_open = cx.windows().contains(&handle);
    assert!(still_open, "Cancel must keep the window open");
    let still_running = cx.update(|app| {
        view.read_with(app, |v, _| {
            v.sessions
                .values()
                .any(|chat| chat.running || chat.state.waiting_for_approval())
        })
    });
    assert!(still_running, "Cancel must keep the running task");
    // Asking again raises the card; "Close, keep the model" closes and
    // runs no script — the fake chao left no line.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| v.request_close(window, cx));
        window.render_frame(cx);
        window.click("close-card-close", cx);
    })
    .unwrap();
    pump_until_window_gone(cx, handle, "the close after 'Close, keep the model'");
    assert!(
        !order.exists(),
        "'Close, keep the model' must run no script: the chao line stands in {}",
        order.display()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Test 3, part 1: "Stop the model and close" runs the stop script once
/// and closes after it.
#[gpui_kit::test]
async fn stop_the_model_and_close_runs_the_stop_once_and_closes(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_close_home("stop-ok", false);
    let _home = crate::model_control::HomeOverride::set(&dir);
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut v = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // The model up: the card keeps the stop button.
            v.title_status = Some(model_up_status());
            v
        })
    })
    .await;
    let shown = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx| v.request_close(window, cx))
        })
        .unwrap();
    assert!(!shown, "the model up must raise the card");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let text = close_card_text(&view, cx);
    assert!(
        text.contains("The model stays loaded on the cards unless you stop it."),
        "the model note is missing: {text}"
    );
    // The stop: the script runs once and the window closes after it.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("close-card-stop", cx);
    })
    .unwrap();
    pump_until_window_gone(cx, handle, "the close after the stop");
    let lines: Vec<String> = std::fs::read_to_string(&order)
        .expect("the stop script ran: no order file")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines,
        vec!["chao".to_string()],
        "the stop script must run exactly once"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Test 3, part 2: a failing stop script keeps the window open, the card
/// shows its error, and no close happened.
#[gpui_kit::test]
async fn a_failing_stop_keeps_the_window_open_with_its_error(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    // The fake chao without the exec bit: the stop's spawn fails.
    let (dir, _order) = fake_close_home("stop-fail", true);
    let _home = crate::model_control::HomeOverride::set(&dir);
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut v = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            v.title_status = Some(model_up_status());
            v
        })
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| v.request_close(window, cx));
        window.render_frame(cx);
        window.click("close-card-stop", cx);
    })
    .unwrap();
    // The stop fails at once (the spawn): pump until the card shows the
    // error — the window stays.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let failed = cx.update(|app| {
            view.read_with(app, |v, _| match &v.close_card {
                Some(card) => matches!(card.phase, crate::close::ClosePhase::Failed(_)),
                None => false,
            })
        });
        if failed {
            break;
        }
        assert!(Instant::now() < deadline, "the stop's failure never reached the card");
        std::thread::sleep(Duration::from_millis(20));
    }
    let text = close_card_text(&view, cx);
    assert!(
        text.contains("Could not stop the model:"),
        "the card must show the stop's error: {text}"
    );
    assert!(
        cx.windows().contains(&handle),
        "a failing stop must keep the window open"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Test 4: a session whose last turn ended with "stdin closed: ..." shows
/// the new line and the "Continue" button; a click sends the message
/// once. An older cut turn shows the line without the button.
#[gpui_kit::test]
async fn the_cut_turn_shows_continue_and_sends_once(cx: &mut TestAppContext) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let rec = std::env::temp_dir().join(format!("dsh-rs-close-cut-{nanos}"));
    let rec_path = rec.display().to_string();
    let client = spawn_fake_sidebar_server(&rec_path, None, true);
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, Some(client), CWD.into(), cap.clone()))
    })
    .await;
    // The initialize handshake: the view must be initialized to send.
    pump_view_until(cx, &view, "the initialize answer", |v| v.initialized);
    let session_id = cx.update(|app| view.read_with(app, |v, _| v.active.clone().expect("the active")));
    // Two turns, both cut by the close: the first ends "stdin closed: ...",
    // then a new turn starts and ends the same way.
    let cut = |seq: u64| {
        serde_json::json!({
            "type": "turn/end",
            "seq": seq,
            "time": "2026-12-31T00:00:00Z",
            "data": {
                "turn": seq,
                "reason": {
                    "kind": "error",
                    "error": {"message": "stdin closed: stopped before the next model step"}
                }
            }
        })
    };
    let turn_start = |seq: u64| {
        serde_json::json!({
            "type": "turn/start", "seq": seq, "time": "2026-12-31T00:00:00Z",
            "data": { "turn": seq }
        })
    };
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(
                event_notification(&session_id, turn_start(1)),
                cx,
            );
            v.on_server_msg(event_notification(&session_id, cut(2)), cx);
            v.on_server_msg(
                event_notification(&session_id, turn_start(3)),
                cx,
            );
            v.on_server_msg(event_notification(&session_id, cut(4)), cx);
        })
    });
    // The two notices: the new line, and the cut mark on the newest.
    let (texts, cut_index) = cx.update(|app| {
        view.read_with(app, |v, _| {
            let chat = v.active_chat().expect("the active session");
            let texts: Vec<String> = chat
                .state
                .items
                .iter()
                .filter(|item| item.kind == ItemKind::Notice)
                .map(|item| item.text.clone())
                .collect();
            let cut_index = chat.state.items.len() - 1;
            (texts, cut_index)
        })
    });
    assert_eq!(
        texts,
        vec![
            "Rustia was closed during this task.".to_string(),
            "Rustia was closed during this task.".to_string()
        ],
        "both cut turns must show the new line, not the raw error"
    );
    assert_eq!(
        cx.update(|app| view.read_with(app, |v, _| {
            v.active_chat().unwrap().state.cut_notice
        })),
        Some(cut_index),
        "the cut mark belongs to the newest cut turn"
    );
    // The newest cut turn draws the "Continue" button; the older one does
    // not. The permission line stands under the button.
    cx.update_window(_handle, |_, window, cx| {
        window.render_frame(cx);
        let _ = window.find(format!("continue-cut-{cut_index}")).bounds();
        assert!(
            window.try_find(format!("continue-cut-0")).is_none(),
            "the older cut turn must not carry the button"
        );
    })
    .unwrap();
    // The click sends the continue message once, the same way the text
    // box does, and the button goes away.
    cx.update_window(_handle, |_, window, cx| {
        window.click(format!("continue-cut-{cut_index}"), cx);
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let content = loop {
        cx.run_until_parked();
        let content = std::fs::read_to_string(&rec).unwrap_or_default();
        if content.contains("Continue the task from where it stopped.") {
            break content;
        }
        assert!(Instant::now() < deadline, "the continue message never reached the wire");
        std::thread::sleep(Duration::from_millis(20));
    };
    let count = content
        .matches("Continue the task from where it stopped.")
        .count();
    assert_eq!(
        count, 1,
        "the click must send the message exactly once: {content}"
    );
    let button_gone = cx.update(|app| {
        view.read_with(app, |v, _| {
            v.active_chat().unwrap().state.cut_notice.is_none()
        })
    });
    assert!(button_gone, "the button must go away after the click");
    leak_client(cx, &view);
    let _ = std::fs::remove_file(&rec);
}