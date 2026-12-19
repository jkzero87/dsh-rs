//! Layout tests for the chat window (piece 10 step 2).
//!
//! They open a real 960x700 test window with the production `ChatView` (no
//! client: `ChatView::new` takes `Option<Client>`), render one frame through
//! the test platform, and read the bounds that the `on_prepaint` probes in
//! `ChatView::render` captured: the title bar, the input row, the Send/Stop
//! button and the footer must all have a positive size and lie fully inside
//! the window, and the title bar must sit flush against the window top.
//!
//! The probes are layout-neutral (zero-size canvas elements), so these tests
//! exercise the real render tree. Before the flex fixes they failed:
//! `div().flex_col()` / `div().flex_row()` without `.flex()` leave
//! `display: block`, the message scroller took the whole window height and
//! the input row and footer fell below the window bottom.
//!
//! Per the Kit testing guide: import types explicitly and write
//! `#[gpui_kit::test]`. A `use gpui_kit::*;` glob here would import the
//! `test` macro, which shadows the built-in `#[test]` inside the macro's own
//! expansion and sends it into unbounded re-expansion.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    App, AppContext, Bounds, Entity, Pixels, TestAppContext, Window, WindowBounds, WindowOptions,
    px, size,
};

use super::client::{Client, ClientOpts};
use super::state::{Item, ItemKind, ToolInfo, ToolStatus};
use super::ChatView;

const CWD: &str = "/tmp/dsh-layout-test";
const WIDTH: f32 = 960.;
const HEIGHT: f32 = 700.;

type Probe = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;

fn probe() -> Probe {
    Rc::new(RefCell::new(HashMap::new()))
}

/// Assert every probed region has a positive size and lies inside a
/// `WIDTH`x`HEIGHT` window anchored at the origin.
fn assert_regions_inside_window(probe: &Probe) {
    let bounds = probe.borrow();
    assert!(
        !bounds.is_empty(),
        "the draw captured no bounds; the probes never ran"
    );
    for name in ["title-bar", "input-row", "send", "footer"] {
        let Some(b) = bounds.get(name) else {
            panic!(
                "no bounds captured for `{name}`; captured: {:?}",
                bounds.keys().collect::<Vec<_>>()
            );
        };
        assert!(
            b.size.width > px(0.) && b.size.height > px(0.),
            "`{name}` collapsed to zero size: {b:?}"
        );
        assert!(
            b.origin.x >= px(0.) && b.origin.y >= px(0.),
            "`{name}` starts outside the window: {b:?}"
        );
        assert!(
            b.origin.x + b.size.width <= px(WIDTH),
            "`{name}` extends past the right window edge: {b:?}"
        );
        assert!(
            b.origin.y + b.size.height <= px(HEIGHT),
            "`{name}` extends below the window bottom: {b:?}"
        );
    }
    // The kit title bar is the first row of the window, so it sits flush
    // against the top edge (Juan 2026-12-18).
    let title_bar = bounds.get("title-bar").expect("title-bar bounds");
    assert_eq!(
        title_bar.origin.y,
        px(0.),
        "the title bar is not flush with the window top: {title_bar:?}"
    );
}

/// Open the 960x700 test window with the given `ChatView` builder, render one
/// frame, and leave the probes populated for `assert_regions_inside_window`.
async fn open_draw_and_check(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<ChatView> + 'static,
) {
    cx.update(gpui_kit::init);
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
                build,
            )
        })
        .await
        .expect("open test window");

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
}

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
async fn fifty_items_keep_controls_inside_the_window(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            for i in 0..50 {
                view.state.items.push(Item {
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
                });
            }
            view.scroller.update(cx, |s, cx| s.append(50, cx));
            view
        })
    })
    .await;
    assert_regions_inside_window(&capture);
}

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
            view.state.apply(super::state::AppMsg::ApprovalRequest {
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
    // The fake server answers the first line it reads, signals, then
    // blocks on the next read until stdin closes, so it stays alive like
    // a real server. The settle sleep lets the client's reader thread
    // deliver the answer into the channel before the test looks away.
    let client = Client::spawn_with(
        "/bin/sh",
        &[
            "-c",
            &format!(
                "read _line; printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"ok\":true}}}}'; sleep 0.1; touch '{}'; read _rest",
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
                view.state.items.push(Item {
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
                        })
                    } else {
                        None
                    },
                    open: false,
                    approval: None,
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
