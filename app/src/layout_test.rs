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

use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    App, AppContext, Bounds, Entity, Pixels, TestAppContext, Window, WindowBounds, WindowOptions,
    px, size,
};

use super::state::{Item, ItemKind};
use super::ChatView;

const CWD: &str = "/tmp/dsh-layout-test";
const WIDTH: f32 = 960.;
const HEIGHT: f32 = 700.;

type Probe = Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>;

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
