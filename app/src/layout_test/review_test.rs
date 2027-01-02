use super::*;

/// File panel part 1: with the file panel open, Escape closes it and does
/// NOT stop a running turn. The settings panel is checked first, as now;
/// the file panel is next. Before the Escape, the list has a height of its
/// own (over 200 px) and the row's number is `ix + 1`.
#[gpui_kit::test]
async fn escape_closes_the_file_panel_without_stopping_the_turn(cx: &mut TestAppContext) {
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

    // The session on screen runs with a message waiting in the queue, and
    // the composer holds the focus, like in the running window, so the
    // Escape travels the input's escape action.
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

    // A click on a file opens the panel: a real text file of 120 lines,
    // opened at line 40.
    std::fs::create_dir_all(CWD).expect("create the test dir");
    let file = format!("{CWD}/file-panel-lines.txt");
    let content: String = (1..=120).map(|n| format!("line {n}\n")).collect();
    std::fs::write(&file, content).expect("write the file-panel fixture");
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.open_file(file.clone(), 40, None, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.file_panel.is_some())),
        "open_file did not open the file panel"
    );

    // Let the read land, then draw the lines.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let loaded = cx.update(|app| {
            view.update(app, |v, _| {
                v.file_panel
                    .as_ref()
                    .is_some_and(|p| matches!(p.content, FileContent::Lines(_)))
            })
        });
        if loaded || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    // The list has a height of its own: more than 200 px high.
    let list = {
        let bounds = capture.borrow();
        bounds
            .get("file-panel-lines")
            .cloned()
            .expect("no file-panel-lines bounds")
    };
    assert!(
        f32::from(list.size.height) > 200.,
        "the file panel list is not more than 200 px high: {list:?}"
    );

    // The row's number: index 39 is line 40, though the panel opened at
    // line 40.
    assert_eq!(row_number(39), 40, "the row's number is not ix + 1");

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
            (v.file_panel.is_some(), chat.running, chat.queue.clone())
        })
    });
    assert!(!open, "Escape did not close the file panel");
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

/// File panel focus: closing the panel gives the focus back to the
/// composer. At 960x700 with the sidebar open the panel takes the place of
/// the chat and the root takes the focus; Escape closes the panel and the
/// text box takes the focus back.
#[gpui_kit::test]
async fn closing_the_file_panel_gives_the_focus_back_to_the_composer(
    cx: &mut TestAppContext,
) {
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

    // The composer holds the focus.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.focus(window, cx));
        });
        window.render_frame(cx);
    })
    .unwrap();

    // A click on a real text file opens the panel.
    std::fs::create_dir_all(CWD).expect("create the test dir");
    let file = format!("{CWD}/file-panel-focus.txt");
    std::fs::write(&file, "line 1\nline 2\n").expect("write the file-panel fixture");
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.open_file(file.clone(), 1, None, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    // The panel takes the whole room at 960x700: the root holds the focus.
    let root_focused = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |v, _| v.root_focus.is_focused(window))
        })
        .unwrap();
    assert!(
        root_focused,
        "after opening the file panel the root does not hold the focus"
    );

    // Escape closes the panel and gives the focus back to the composer.
    cx.update_window(handle, |_, window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let (open, composer_focused) = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx| {
                let open = v.file_panel.is_some();
                let focused = v
                    .textarea
                    .read(cx)
                    .presentation()
                    .focus_handle()
                    .is_focused(window);
                (open, focused)
            })
        })
        .unwrap();
    assert!(!open, "Escape did not close the file panel");
    assert!(
        composer_focused,
        "closing the file panel did not give the focus back to the composer"
    );
}

/// File panel part 4, review 2026-12-25: the crowding case. The user drags
/// the panel to its drag floor (360 px), opens a long-named file the agent
/// edited in three places — so the header also carries "3 changes" and the
/// ‹ › arrows — and selects lines 1204–1318, so the header carries the ask
/// button. The file has more than 1300 lines. The ✕ at the header's right
/// must stay inside the window and the ask button must keep its full text
/// width without overlapping its neighbours. The panel sits flush against
/// the window's right edge, so a header wider than the panel pushes the ✕
/// past the edge, invisible and unclickable.
#[gpui_kit::test]
async fn a_selection_keeps_the_close_button_inside_the_window(cx: &mut TestAppContext) {
    let cap = probe();
    // A 1600x700 window, sidebar closed: the panel takes the drag floor,
    // 360 px, flush against the window's right edge.
    let (view, handle) = open_bare_view(cx, 1600., HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.initialized = true;
            view.sidebar = false;
            // As if the user dragged the panel's handle to its floor.
            view.file_panel_width_pref = Some(crate::file_panel::MIN_PANEL_WIDTH);
            view
        })
    })
    .await;

    // A long-named file with more than 1300 lines. Three of its lines hold
    // the `new` text of three edits, so the read marks three changed ranges
    // and the header shows "3 changes" and the arrows.
    std::fs::create_dir_all(CWD).expect("create the test dir");
    let file = format!("{CWD}/2026-12-24-quarterly-review-notes.md");
    let edits = [("line 100", "ALPHA"), ("line 700", "BETA"), ("line 1200", "GAMMA")];
    let content: String = (1..=1400)
        .map(|n| {
            let line = match n {
                100 => "ALPHA".to_string(),
                700 => "BETA".to_string(),
                1200 => "GAMMA".to_string(),
                _ => format!("line {n}"),
            };
            format!("{line}\n")
        })
        .collect();
    std::fs::write(&file, content).expect("write the file-panel fixture");

    // Record the three edits in the session so `open_file` reads them.
    cx.update(|app| {
        view.update(app, |v, _| {
            let state = v.active_state_mut().expect("an active session");
            for (old, new) in edits {
                state.items.push(Item {
                    kind: ItemKind::ToolCall,
                    text: String::new(),
                    tool: Some(ToolInfo {
                        name: "edit".into(),
                        args: String::new(),
                        status: ToolStatus::Ok,
                        result_note: None,
                        background: false,
                        job: None,
                        file: Some((file.clone(), 1)),
                        edit: Some(FileEdit {
                            old: old.to_string(),
                            new: new.to_string(),
                            all: false,
                        }),
                        started_at: None,
                        duration_ms: None,
                    }),
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
            }
        })
    });

    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.open_file(file.clone(), 1, None, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    // Let the read land, then draw the lines.
    pump_view_until(cx, &view, "the file panel to read its lines", |v| {
        v.file_panel
            .as_ref()
            .is_some_and(|p| matches!(p.content, FileContent::Lines(_)))
    });

    // The three edits mark three well-separated changed ranges.
    let ranges = cx.update(|app| {
        view.update(app, |v, _| {
            v.file_panel.as_ref().map(|p| p.ranges.clone())
        })
    });
    assert_eq!(
        ranges.as_deref(),
        Some(&[99..100, 699..700, 1199..1200][..]),
        "the three edits did not mark three changed ranges"
    );

    // The user selects lines 1204–1318: click line 1204, then shift+click
    // line 1318. The list is virtualised and the two ends do not fit one
    // viewport, so set the selection the clicks leave behind (indexes from
    // 0). The header then carries the ask button.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| {
            if let Some(panel) = v.file_panel.as_mut() {
                panel.selected = Some((1203, 1317));
            }
        });
        window.render_frame(cx);
    })
    .unwrap();
    let selected = cx.update(|app| {
        view.update(app, |v, _| {
            v.file_panel
                .as_ref()
                .and_then(|panel| panel.selected)
        })
    });
    assert_eq!(
        selected,
        Some((1203, 1317)),
        "lines 1204–1318 are not selected"
    );

    // The ✕ at the header's right stays inside the window, and the ask
    // button keeps its full width without overlapping the ✕.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let close = window.find("file-panel-close");
        let ask = window.find("file-panel-ask");
        let cb = close.bounds();
        let ab = ask.bounds();
        assert!(
            cb.origin.x + cb.size.width <= px(1600.),
            "the ✕ lies outside the window with 3 changes, a range selection and 1400 lines: {cb:?}"
        );
        // "Ask 1204–1318" lays out at about 125 px; a truncated or shrunk
        // button would be far narrower.
        assert!(
            ab.size.width >= px(100.),
            "the ask button lost its full text width: {ab:?}"
        );
        assert!(
            ab.origin.x + ab.size.width <= cb.origin.x,
            "the ask button overlaps the ✕: ask {ab:?}, close {cb:?}"
        );
    })
    .unwrap();
}

/// A `turn/end` event of the given reason kind (the automatic review tests
/// need a stopped turn, so the kind is a parameter).
fn turn_end_event_of_kind(seq: u64, kind: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "turn/end",
        "seq": seq,
        "time": "2026-12-26T00:00:00Z",
        "data": { "turn": 1, "reason": {"kind": kind} }
    })
}

/// A `session.changes` notification for `session_id`: `turn` and one entry
/// per file in `files` (each a modified text file with a one-line diff).
fn changes_notification(session_id: &str, turn: u64, files: &[&str]) -> ServerMsg {
    let files_json: Vec<serde_json::Value> = files
        .iter()
        .map(|path| {
            serde_json::json!({
                "path": path,
                "oldPath": null,
                "status": "modified",
                "added": 1,
                "removed": 0,
                "binary": false,
                "diff": format!("@@ -0,0 +1 @@\n+changed {path}\n"),
                "diffCut": false,
            })
        })
        .collect();
    ServerMsg::Notification {
        method: "session.changes".into(),
        params: serde_json::json!({
            "sessionId": session_id,
            "turn": turn,
            "files": files_json,
            "added": 1,
            "removed": 0,
            "filesCut": false,
            "totalCut": false,
        }),
    }
}

/// Piece 11: a file-changes card with a few files and diffs. The card must
/// keep the window layout intact folded (one header row) and unfolded (the
/// file rows plus one open file's diff).
fn changes_card_files() -> TurnChanges {
    let mut diff = String::new();
    for i in 0..60 {
        diff.push_str(&format!("@@ -{i} +{i} @@\n ctx {i}\n+added {i}\n-removed {i}\n"));
    }
    TurnChanges {
        turn: 1,
        files: vec![
            FileChange {
                path: "src/lib.rs".into(),
                old_path: None,
                status: FileChangeStatus::Modified,
                added: 60,
                removed: 60,
                binary: false,
                diff: diff.clone(),
                diff_cut: false,
            },
            FileChange {
                path: "src/new.rs".into(),
                old_path: None,
                status: FileChangeStatus::Added,
                added: 3,
                removed: 0,
                binary: false,
                diff: "@@ -0 +1 @@\n+one\n+tWO\n+three\n".into(),
                diff_cut: false,
            },
            FileChange {
                path: "src/gone.rs".into(),
                old_path: None,
                status: FileChangeStatus::Deleted,
                added: 0,
                removed: 9,
                binary: false,
                diff: "@@ -1 +0 @@\n-gone\n".into(),
                diff_cut: false,
            },
        ],
        added: 63,
        removed: 69,
        files_cut: false,
        total_cut: false,
    }
}

#[gpui_kit::test]
async fn a_folded_file_changes_card_keeps_the_layout(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.active_state_mut().unwrap().items.push(Item {
                kind: ItemKind::FileChanges,
                text: String::new(),
                tool: None,
                open: false,
                approval: None,
                changes: Some(changes_card_files()),
                time: None,
            });
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;
    // Folded, the card is one header row: the window layout must not move.
    assert_regions_inside_window(&capture);
}

#[gpui_kit::test]
async fn an_unfolded_file_changes_card_with_a_long_diff_keeps_the_layout(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            let state = view.active_state_mut().unwrap();
            state.items.push(Item {
                kind: ItemKind::FileChanges,
                text: String::new(),
                tool: None,
                open: true,
                approval: None,
                changes: Some(changes_card_files()),
                time: None,
            });
            // Unfold the first file's diff: the long one.
            if let Some(chat) = view.active_chat_mut() {
                chat.open_diff_file.insert(0, 0);
            }
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;
    assert_regions_inside_window(&capture);
}

/// The optional automatic review tests (2026-12-27): a bare view with the
/// setting on or off, the review folder at a temp directory and the
/// reviewed session's folder set. Returns the view, its window handle and
/// the reviewed session's id.
async fn open_auto_review_view(
    cx: &mut TestAppContext,
    auto_review: bool,
    temp: std::path::PathBuf,
) -> (Entity<ChatView>, gpui_kit::AnyWindowHandle, String) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reviews_dir = temp.clone();
            view.settings.auto_review = auto_review;
            if let Some(chat) = view.active_chat_mut() {
                chat.folder = Some(CWD.to_string());
            }
            view
        })
    })
    .await;
    let active = cx
        .update(|app| view.update(app, |v, _| v.active.clone()))
        .expect("an active session");
    (view, handle, active)
}

/// Pushes a user message into the reviewed session's transcript, before the
/// changes card the events add.
fn push_review_user(view: &Entity<ChatView>, cx: &mut TestAppContext, text: &str) {
    cx.update(|app| {
        view.update(app, |v, _| {
            if let Some(state) = v.active_state_mut() {
                state.items.push(Item {
                    kind: ItemKind::User,
                    text: text.into(),
                    tool: None,
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                });
            }
        })
    });
}

/// Feeds a `turn/end` of the given reason kind and a `session.changes` for
/// `active` (the normal order: the turn ends, then the changes land), and
/// returns the session count afterwards.
fn feed_turn_and_changes(
    view: &Entity<ChatView>,
    cx: &mut TestAppContext,
    active: &str,
    end_kind: &str,
    files: &[&str],
) -> usize {
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(
                event_notification(active, turn_end_event_of_kind(1, end_kind)),
                cx,
            );
        })
    });
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(changes_notification(active, 1, files), cx);
        })
    });
    cx.update(|app| view.update(app, |v, _| v.sessions.len()))
}

/// The optional automatic review (2026-12-27): with the setting on, a turn
/// that ends well and changes code starts the review by itself — one new
/// session, its prompt out with the effort "high" and the reviewed folder,
/// while the session on screen and the composer text stay as they were.
#[gpui_kit::test]
async fn auto_review_starts_when_a_task_ends_well(cx: &mut TestAppContext) {
    let temp = std::env::temp_dir().join(format!("dsh-auto-review-on-{}", uuid::Uuid::new_v4()));
    let check_dir = temp.clone();
    let (view, handle, active) = open_auto_review_view(cx, true, temp).await;

    // The composer carries a text the review must not touch.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("my draft", window, cx));
        });
    })
    .unwrap();
    let composer_before = cx.update(|app| {
        view.update(app, |v, cx| v.textarea.update(cx, |t, _| t.value().to_string()))
    });
    let sessions_before = cx.update(|app| view.update(app, |v, _| v.sessions.len()));

    push_review_user(&view, cx, "fix the bug");
    let sessions_after = feed_turn_and_changes(&view, cx, &active, "completed", &["src/lib.rs"]);

    // Exactly one new session; the reviewed one stays on screen.
    assert_eq!(
        sessions_after,
        sessions_before + 1,
        "the review did not open exactly one new session"
    );
    let active_after = cx.update(|app| view.update(app, |v, _| v.active.clone()));
    assert_eq!(active_after, Some(active.clone()), "the screen changed session");

    // The composer text did not change.
    let composer_after = cx.update(|app| {
        view.update(app, |v, cx| v.textarea.update(cx, |t, _| t.value().to_string()))
    });
    assert_eq!(composer_after, composer_before, "the composer text changed");

    // The new session: the effort "high", the reviewed folder, the prompt
    // out (running) and an empty draft.
    let (new_id, effort, folder, running, draft) = cx.update(|app| {
        view.update(app, |v, _| {
            let id = v
                .sessions
                .keys()
                .find(|id| id.as_str() != active.as_str())
                .expect("the new session");
            let chat = v.sessions.get(id).expect("the new session");
            (
                id.clone(),
                chat.effort.clone(),
                chat.folder.clone(),
                chat.running,
                chat.draft.clone(),
            )
        })
    });
    assert_eq!(effort, "high", "the review session's effort is not high");
    assert_eq!(folder, Some(CWD.to_string()), "the review lost the folder");
    assert!(running, "the review prompt did not go out");
    assert_eq!(draft, "", "the review session's draft is not empty");
    // The diff file was written to the temp folder, never the real home.
    let diff_path = check_dir.join(format!("{new_id}-turn-1.diff"));
    assert!(
        diff_path.is_file(),
        "the diff file was not written: {}",
        diff_path.display()
    );
    let _ = std::fs::remove_dir_all(&check_dir);
}

/// The optional automatic review stays quiet — no new session — when any one
/// of the conditions fails: the setting off, the turn stopped, only `.md`
/// files changed, a text waits in the queue, the session is itself a review,
/// or the log was opened from the sidebar.
#[gpui_kit::test]
async fn auto_review_stays_quiet_when_a_condition_fails(cx: &mut TestAppContext) {
    // The setting is off.
    let temp = std::env::temp_dir().join(format!("dsh-auto-review-off-{}", uuid::Uuid::new_v4()));
    let (view, _handle, active) = open_auto_review_view(cx, false, temp.clone()).await;
    let before = cx.update(|app| view.update(app, |v, _| v.sessions.len()));
    push_review_user(&view, cx, "fix the bug");
    let after = feed_turn_and_changes(&view, cx, &active, "completed", &["src/lib.rs"]);
    assert_eq!(after, before, "the setting off still started a review");

    // The turn was stopped (aborted), not completed.
    let temp = std::env::temp_dir().join(format!("dsh-auto-review-abort-{}", uuid::Uuid::new_v4()));
    let (view, _handle, active) = open_auto_review_view(cx, true, temp.clone()).await;
    let before = cx.update(|app| view.update(app, |v, _| v.sessions.len()));
    push_review_user(&view, cx, "fix the bug");
    let after = feed_turn_and_changes(&view, cx, &active, "aborted", &["src/lib.rs"]);
    assert_eq!(after, before, "a stopped turn started a review");

    // Only `.md` files changed.
    let temp = std::env::temp_dir().join(format!("dsh-auto-review-md-{}", uuid::Uuid::new_v4()));
    let (view, _handle, active) = open_auto_review_view(cx, true, temp.clone()).await;
    let before = cx.update(|app| view.update(app, |v, _| v.sessions.len()));
    push_review_user(&view, cx, "fix the bug");
    let after = feed_turn_and_changes(&view, cx, &active, "completed", &["README.md", "NOTES.md"]);
    assert_eq!(after, before, "only markdown started a review");

    // A text waits in the queue.
    let temp = std::env::temp_dir().join(format!("dsh-auto-review-queue-{}", uuid::Uuid::new_v4()));
    let (view, _handle, active) = open_auto_review_view(cx, true, temp.clone()).await;
    cx.update(|app| {
        view.update(app, |v, _| {
            if let Some(chat) = v.active_chat_mut() {
                chat.queue.push("a text".into());
            }
        })
    });
    let before = cx.update(|app| view.update(app, |v, _| v.sessions.len()));
    push_review_user(&view, cx, "fix the bug");
    let after = feed_turn_and_changes(&view, cx, &active, "completed", &["src/lib.rs"]);
    assert_eq!(after, before, "a queued text started a review");

    // The session is itself a review: the nearest user item starts with the
    // review template's first line.
    let temp =
        std::env::temp_dir().join(format!("dsh-auto-review-self-{}", uuid::Uuid::new_v4()));
    let (view, _handle, active) = open_auto_review_view(cx, true, temp.clone()).await;
    let before = cx.update(|app| view.update(app, |v, _| v.sessions.len()));
    push_review_user(&view, cx, crate::review::review_request_prefix());
    let after = feed_turn_and_changes(&view, cx, &active, "completed", &["src/lib.rs"]);
    assert_eq!(after, before, "a review session started a review");
    let _ = std::fs::remove_dir_all(&temp);

    // The log was opened from the sidebar: a `Loaded` session never starts a
    // review, whatever its turn and changes.
    let temp = std::env::temp_dir().join(format!("dsh-auto-review-side-{}", uuid::Uuid::new_v4()));
    let (view, _handle, _active) = open_auto_review_view(cx, true, temp.clone()).await;
    cx.update(|app| {
        view.update(app, |v, _| {
            v.ensure_session("sidebar-session");
        })
    });
    let before = cx.update(|app| view.update(app, |v, _| v.sessions.len()));
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(
                event_notification("sidebar-session", turn_end_event_of_kind(1, "completed")),
                cx,
            );
        })
    });
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.on_server_msg(changes_notification("sidebar-session", 1, &["src/lib.rs"]), cx);
        })
    });
    let after = cx.update(|app| view.update(app, |v, _| v.sessions.len()));
    assert_eq!(after, before, "the sidebar session started a review");
    let _ = std::fs::remove_dir_all(&temp);
}

/// Review task (Juan 2026-12-25): the changes card's "Review" action opens
/// another session — the reviewed session's folder, the effort "high" —
/// with the review prompt in the composer and no messages in the new
/// session. The view's review folder points at a temp directory, so the
/// test never writes in the real home.
#[gpui_kit::test]
async fn start_review_opens_a_session_with_the_prompt_ready(cx: &mut TestAppContext) {
    let temp = std::env::temp_dir().join(format!("dsh-review-test-{}", uuid::Uuid::new_v4()));
    let check_dir = temp.clone();
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reviews_dir = temp.clone();
            if let Some(chat) = view.active_chat_mut() {
                chat.folder = Some(CWD.to_string());
            }
            let state = view.active_state_mut().unwrap();
            state.items.push(Item {
                kind: ItemKind::User,
                text: "fix the bug".into(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            });
            state.items.push(Item {
                kind: ItemKind::FileChanges,
                text: String::new(),
                tool: None,
                open: false,
                approval: None,
                changes: Some(changes_card_files()),
                time: None,
            });
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    })
    .await;

    let old_id = cx.update(|app| view.update(app, |v, _| v.active.clone()));
    // A click runs inside `update_window`; the review action is called there,
    // as the button's handler does.
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| v.start_review(1, cx))
    })
    .unwrap();

    // The new session is on screen: another id, the effort "high", the
    // reviewed session's folder, and no messages.
    let (new_id, effort, folder, count) = cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("a session on screen");
            let chat = v.sessions.get(&id).expect("the new session");
            (
                id,
                chat.effort.clone(),
                chat.folder.clone(),
                chat.state.items.len(),
            )
        })
    });
    assert_ne!(
        old_id,
        Some(new_id.clone()),
        "the review did not open another session"
    );
    assert_eq!(effort, "high", "the review session's effort is not high");
    assert_eq!(
        folder,
        Some(CWD.to_string()),
        "the review session lost the reviewed folder"
    );
    assert_eq!(count, 0, "the review session has messages");

    // The composer carries the review prompt, and the diff file is in the
    // temp folder — the real home stays untouched.
    let value = cx.update(|app| {
        view.update(app, |v, cx| {
            v.textarea.update(cx, |t, _| t.value().to_string())
        })
    });
    let diff_path = check_dir.join(format!("{new_id}-turn-1.diff"));
    let expected =
        crate::review::review_prompt("fix the bug", &diff_path.to_string_lossy());
    assert_eq!(value, expected, "the composer does not carry the prompt");
    assert!(
        diff_path.is_file(),
        "the diff file was not written: {}",
        diff_path.display()
    );
    let _ = std::fs::remove_dir_all(&check_dir);
}

/// Fix task (Juan 2026-12-25): the "Fix" button under a review report opens
/// another session — the reviewed session's folder, the default effort —
/// with the fix prompt of the report in the composer and no messages in the
/// new session. The action runs inside `update_window`, as the button's
/// click does; the composer is read in a later update.
#[gpui_kit::test]
async fn start_fix_opens_a_session_with_the_report_ready(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.default_effort = "low".to_string();
            if let Some(chat) = view.active_chat_mut() {
                chat.folder = Some(CWD.to_string());
            }
            let state = view.active_state_mut().unwrap();
            state.items.push(Item {
                kind: ItemKind::User,
                text: crate::review::review_prompt("fix the bug", "/tmp/x.diff"),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            });
            state.items.push(Item {
                kind: ItemKind::AssistantText,
                text: "the report: fault one is real".into(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            });
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    })
    .await;

    let old_id = cx.update(|app| view.update(app, |v, _| v.active.clone()));
    // A click runs inside `update_window`; the fix action is called there,
    // as the button's handler does.
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |v, cx| v.start_fix(1, cx))
    })
    .unwrap();

    // The new session is on screen: another id, the default effort, the
    // reviewed session's folder, and no messages.
    let (new_id, effort, folder, count) = cx.update(|app| {
        view.update(app, |v, _| {
            let id = v.active.clone().expect("a session on screen");
            let chat = v.sessions.get(&id).expect("the new session");
            (
                id,
                chat.effort.clone(),
                chat.folder.clone(),
                chat.state.items.len(),
            )
        })
    });
    assert_ne!(
        old_id,
        Some(new_id.clone()),
        "the fix did not open another session"
    );
    assert_eq!(
        effort, "low",
        "the fix session did not take the default effort"
    );
    assert_eq!(
        folder,
        Some(CWD.to_string()),
        "the fix session lost the reviewed folder"
    );
    assert_eq!(count, 0, "the fix session has messages");

    // The composer carries the fix prompt of the report, with the reviewed
    // change "not known" (the session has no sidebar row) and no placeholder
    // left.
    let value = cx.update(|app| {
        view.update(app, |v, cx| {
            v.textarea.update(cx, |t, _| t.value().to_string())
        })
    });
    let expected =
        crate::review::fix_prompt("the report: fault one is real", "not known");
    assert_eq!(value, expected, "the composer does not carry the fix prompt");
    assert!(
        !value.contains("{REPORT}") && !value.contains("{CHANGE}"),
        "a placeholder is left: {value}"
    );
}
