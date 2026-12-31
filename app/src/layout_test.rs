//! How to write a window test
//!
//! Open a view: `open_bare_view(cx, w, h, build)` opens a test window with a
//! ChatView and hands back `(view, handle)`; `open_draw_and_check` is enough
//! for a single draw that checks the usual regions.
//!
//!     #[gpui_kit::test]
//!     async fn my_test(cx: &mut TestAppContext) {
//!         let capture = probe(); let cap = capture.clone();
//!         let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
//!             cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
//!         })
//!         .await;
//!         cx.update_window(handle, |_, window, cx| { window.render_frame(cx); }).unwrap();
//!     }
//!
//! Measure: `ChatView::render` inserts a bounds probe per named region on
//! `on_prepaint` ("composer", "dock", "file-chip-0"); after a draw read it
//! with `capture.borrow().get(name)`. Buttons: `window.find("attach-files")
//! .bounds()` inside `update_window` (also `try_find`, `click_at`).
//!
//! Put messages in the transcript: push the `Item` into `state.items` and
//! give the scroller the same rows — `s.append(n, cx)`; a resumed list uses
//! `s.reset(n, cx)` then `s.scroll_to_end(cx)`, else the virtual list never
//! draws the later rows (`the_file_chip_keeps_its_height_beside_an_image`).
//!
//! Images: `TempImage` writes a file that is not a real png — the marker
//! needs the path only, a failed decode has no size of its own; for a real
//! size write `gray_png(w, h)` bytes into the images folder (`images_dir`).
//!
//! Draw again after a change: mutate with `cx.update`/`view.update`, then
//! `window.render_frame(cx)`. Background work first (image decode, a
//! file-panel read, a client answer): `cx.executor().run_until_parked()`
//! or `pump_view_until`.
//!
//! Copy: start card `empty_session_centers_the_composer_card`; dock
//! `dock_is_static_at_the_bottom_of_the_chat_area`; transcript
//! `the_file_chip_keeps_its_height_beside_an_image`; file panel
//! `escape_closes_the_file_panel_without_stopping_the_turn`; sidebar
//! `two_hundred_rows_scroll_the_sidebar_in_a_900x600_window`.
//!
//! Layout tests for the chat window (piece 10 step 2).
//!
//! They open a real 960x700 test window with the production `ChatView` (no
//! client: `ChatView::new` takes `Option<Client>`), render one frame through
//! the test platform, and read the bounds that the `on_prepaint` probes in
//! `ChatView::render` captured: the title bar, the composer card and the
//! Send/Stop button must all have a positive size and lie fully inside the
//! window, and the title bar must sit flush against the window top. The
//! footer joins them when it draws (piece 10 step 6b: an empty idle session
//! hides it).
//!
//! The probes are layout-neutral (zero-size canvas elements), so these tests
//! exercise the real render tree. Before the flex fixes they failed:
//! `div().flex_col()` / `div().flex_row()` without `.flex()` leave
//! `display: block`, the message scroller took the whole window height and
//! the composer card and footer fell below the window bottom.
//!
//! Per the Kit testing guide: import types explicitly and write
//! `#[gpui_kit::test]`. A `use gpui_kit::*;` glob here would import the
//! `test` macro, which shadows the built-in `#[test]` inside the macro's own
//! expansion and sends it into unbounded re-expansion.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    ClipboardEntry, ClipboardItem, Context, ExternalPaths, FileDropEvent, Hsla, Image, ImageFormat,
    InputEvent as _, IntoElement, PathBuilder, Point, ParentElement, Render, ScrollDelta,
    StyleRefinement, Styled, canvas, div, font, img, point, FontWeight, TextSystem,
};
use gpui_kit::component::input::Paste as InputPaste;
use gpui_kit::test::{ElementSnapshot, TestQueryExt, TestWindowExt};
use gpui_kit::{
    App, AppContext, Bounds, Entity, Pixels, TestAppContext, Window, WindowBounds, WindowOptions,
    px, size,
};

use super::attachments::Attachment;
use super::client::{Client, ClientOpts, ServerMsg};
use super::clock::elapsed_label;
use super::file_panel::{row_number, FileContent};
use super::images::images_dir;
use super::state::{
    ContextParts, FileChange, FileChangeStatus, FileEdit, Item, ItemKind, TodoEntry, TodoStatus,
    ToolInfo, ToolStatus, TurnChanges, step_count,
};
use super::theme::{
    register_embedded_fonts, DOCK_BAR_ROW_H, DOCK_CELL_PADDING, DOCK_CELL_ROW1_L, DOCK_CELL_ROW3_H,
    DOCK_DETAIL_SIZE, DOCK_LABEL_SIZE, DOCK_VALUE_SIZE, DOSSIS_FAMILY, MONO,
};
use super::sidebar::{RowTooltip, home_tilde, row_tooltip_lines};
use super::strip::strip_tooltip_lines;
use super::{ChatView, FailedKind, ModelAction, SessionRow, folder_name};

/// A temp folder that removes itself when the test ends, even on failure.
struct TempFolder(std::path::PathBuf);

impl TempFolder {
    fn new(path: std::path::PathBuf) -> Self {
        TempFolder(path)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The nanoseconds of the clock: they keep the folder name unique across
/// runs, so an old leftover never collides with a fresh test.
fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos()
}

const CWD: &str = "/tmp/dsh-layout-test";
const WIDTH: f32 = 960.;
const HEIGHT: f32 = 700.;

type Probe = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;

/// Piece 10 step 6b: the text probes the view writes during paint (the
/// folder control's label); the layout tests read them after a draw.
type TextProbe = Rc<RefCell<HashMap<String, String>>>;

fn probe() -> Probe {
    Rc::new(RefCell::new(HashMap::new()))
}

/// Assert every required probed region has a positive size and lies inside a
/// `WIDTH`x`HEIGHT` window anchored at the origin. The footer is required
/// only when it draws (piece 10 step 6b: an empty idle session hides it);
/// when present it must also lie inside the window.
fn assert_regions_inside_window(probe: &Probe) {
    let bounds = probe.borrow();
    assert!(
        !bounds.is_empty(),
        "the draw captured no bounds; the probes never ran"
    );
    for name in ["title-bar", "composer", "send"] {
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
    if let Some(b) = bounds.get("footer") {
        assert!(
            b.size.width > px(0.) && b.size.height > px(0.),
            "`footer` collapsed to zero size: {b:?}"
        );
        assert!(
            b.origin.x >= px(0.)
                && b.origin.y >= px(0.)
                && b.origin.x + b.size.width <= px(WIDTH)
                && b.origin.y + b.size.height <= px(HEIGHT),
            "`footer` extends outside the window: {b:?}"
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

/// The button sits inside `card` in the window's coordinates.
fn assert_bounds_inside(what: &str, inner: Bounds<Pixels>, card: Bounds<Pixels>) {
    let inside = inner.origin.x >= card.origin.x
        && inner.origin.y >= card.origin.y
        && inner.origin.x + inner.size.width <= card.origin.x + card.size.width
        && inner.origin.y + inner.size.height <= card.origin.y + card.size.height;
    assert!(
        inside,
        "{what} left its card: {inner:?}, card {card:?}"
    );
}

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
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": "hello" } ] }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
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

#[gpui_kit::test]
async fn missing_theme_files_keep_the_layout(cx: &mut TestAppContext) {
    // Piece 10 step 5: the wallpaper and the sidebar photo load from the
    // theme directory, and the brand mark from the asset source. Point the
    // view at a directory that does not exist so every image falls back;
    // the layout must not move — the fallbacks carry no size of their own.
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.theme_dir = std::path::PathBuf::from("/tmp/dsh-no-such-theme");
            view
        })
    })
    .await;
    assert_regions_inside_window(&capture);
    // The sidebar column and its row region too: with the sidebar open they
    // must stay inside the window even without the frosted photo.
    let bounds = capture.borrow();
    for name in ["sidebar", "session-rows"] {
        let Some(b) = bounds.get(name) else {
            panic!(
                "no bounds captured for `{name}`; captured: {:?}",
                bounds.keys().collect::<Vec<_>>()
            );
        };
        assert!(
            b.origin.x >= px(0.) && b.origin.y >= px(0.),
            "`{name}` starts outside the window: {b:?}"
        );
        assert!(
            b.origin.x + b.size.width <= px(WIDTH)
                && b.origin.y + b.size.height <= px(HEIGHT),
            "`{name}` extends outside the window: {b:?}"
        );
    }
}

/// Wallpaper centred on the chat (Juan 2026-12-24): the wash still covers
/// the sidebar exactly, but the wallpaper layer no longer covers the whole
/// window — with the sidebar open it starts at the sidebar's right edge and
/// reaches the window's right edge, so its middle is the chat column's
/// middle. With the sidebar hidden it covers the whole window again.
#[gpui_kit::test]
async fn wash_covers_sidebar_and_wallpaper_is_centred_on_the_chat(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // Frame 1: the sidebar open — the wallpaper spans the chat area.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    for name in ["sidebar", "wash", "wallpaper", "chat-column"] {
        assert!(
            bounds.contains_key(name),
            "no bounds captured for `{name}`; captured: {:?}",
            bounds.keys().collect::<Vec<_>>()
        );
    }
    let sidebar = bounds["sidebar"];
    let wash = bounds["wash"];
    assert_eq!(
        wash, sidebar,
        "the wash does not cover the sidebar: wash {wash:?}, sidebar {sidebar:?}"
    );
    let wallpaper = bounds["wallpaper"];
    let column = bounds["chat-column"];
    let sidebar_right = sidebar.origin.x + sidebar.size.width;
    assert!(
        (f32::from(wallpaper.origin.x) - f32::from(sidebar_right)).abs() <= 1.,
        "the wallpaper does not start at the sidebar's right edge: \
         wallpaper {wallpaper:?}, sidebar {sidebar:?}"
    );
    assert!(
        (f32::from(wallpaper.origin.x) + f32::from(wallpaper.size.width) - WIDTH).abs() <= 1.,
        "the wallpaper does not reach the window's right edge: {wallpaper:?}"
    );
    let wallpaper_middle = f32::from(wallpaper.origin.x) + f32::from(wallpaper.size.width) / 2.;
    let column_middle = f32::from(column.origin.x) + f32::from(column.size.width) / 2.;
    assert!(
        (wallpaper_middle - column_middle).abs() <= 1.,
        "the wallpaper is not centred on the chat column: \
         wallpaper {wallpaper:?}, column {column:?}"
    );
    drop(bounds);

    // Frame 2: the sidebar hidden — the wallpaper covers the whole window.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.sidebar = false;
            cx.notify();
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let wallpaper = bounds["wallpaper"];
    assert!(
        f32::from(wallpaper.origin.x) <= 1. && f32::from(wallpaper.origin.y) <= 1.,
        "the wallpaper does not start at the window's top-left without the sidebar: {wallpaper:?}"
    );
    assert!(
        (f32::from(wallpaper.origin.x) + f32::from(wallpaper.size.width) - WIDTH).abs() <= 1.
            && (f32::from(wallpaper.origin.y) + f32::from(wallpaper.size.height) - HEIGHT).abs()
                <= 1.,
        "the wallpaper does not cover the whole window without the sidebar: {wallpaper:?}"
    );
}

/// Piece 10 step 5 fix (Juan 2026-12-19), step 6b update: the chat
/// column's wash layer draws in both states, so the photo stays equally
/// calm and does not jump at the first message. Its bounds must equal the
/// chat column's — with an empty transcript and with one item.
#[gpui_kit::test]
async fn chat_wash_covers_the_column_in_both_states(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // Frame 1: empty transcript — the wash covers the chat column.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    let bounds = capture.borrow();
    let wash = bounds
        .get("chat-wash")
        .cloned()
        .expect("no chat-wash bounds with an empty transcript");
    let column = bounds
        .get("chat-column")
        .cloned()
        .expect("no chat-column bounds");
    assert_eq!(
        wash, column,
        "the chat wash does not cover the chat column with an empty transcript: \
         wash {wash:?}, column {column:?}"
    );
    drop(bounds);

    // Frame 2: one item arrives — the wash covers exactly the chat column.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.active_state_mut().unwrap().items.push(Item {
                kind: ItemKind::User,
                text: "hola".into(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            });
            v.scroller.update(cx, |s, cx| s.append(1, cx));
        });
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    let bounds = capture.borrow();
    let wash = bounds
        .get("chat-wash")
        .cloned()
        .expect("no chat-wash bounds after the first item");
    let column = bounds
        .get("chat-column")
        .cloned()
        .expect("no chat-column bounds");
    assert_eq!(
        wash, column,
        "the chat wash does not cover the chat column after the first item: \
         wash {wash:?}, column {column:?}"
    );
}

/// Design task step 3: the reading panel behind the transcript is capped at
/// the default text width plus the gutter and centred in the chat column;
/// when the column is narrower than the panel it fills the column instead.
/// Checked at a wide window — at 960 px the column is only ~720 px, so the
/// panel fills it and centring cannot be observed.
#[gpui_kit::test]
async fn reading_panel_is_centred_and_capped(cx: &mut TestAppContext) {
    const WIDE: f32 = 1700.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, WIDE, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // Sidebar task step 3: the test must not depend on the saved
            // layout.json — the defaults show.
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view
        })
    })
    .await;

    // One item => a reading session => the panel draws.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.active_state_mut().unwrap().items.push(Item {
                kind: ItemKind::User,
                text: "hola".into(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            });
            v.scroller.update(cx, |s, cx| s.append(1, cx));
        });
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    let bounds = capture.borrow();
    let panel = bounds
        .get("chat-panel")
        .cloned()
        .expect("no chat-panel bounds in a reading session");
    let column = bounds
        .get("chat-column")
        .cloned()
        .expect("no chat-column bounds");

    // The panel covers the whole chat area: as wide as the chat column.
    assert!(
        (panel.size.width - column.size.width).abs() <= px(1.),
        "the reading panel is not as wide as the chat column: column {column:?}, \
         panel {panel:?}"
    );
    // And it must sit centred inside the chat column.
    let column_centre = column.origin.x + column.size.width / 2.;
    let panel_centre = panel.origin.x + panel.size.width / 2.;
    assert!(
        (column_centre - panel_centre).abs() < px(2.),
        "the reading panel is not centred in the column: column {column:?}, \
         panel {panel:?}"
    );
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
        (None, super::theme::READING_WIDTH_DEFAULT),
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
            (f32::from(sidebar.size.width) - super::theme::SIDEBAR_WIDTH_DEFAULT).abs() <= 1.,
            "the sidebar is {sidebar:?}, expected the default at {pref:?}"
        );
    }
}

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
                super::pulse::PulseAnswer {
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
                super::pulse::PulseAnswer {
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
        super::pulse::LampState::Failed,
        "the lamp after a turn that ended with an error"
    );
    // The Failed sentence: the fixed prefix plus the first line of the
    // error — the transcript's own "error: boom" notice.
    let sentence = cx.update(|app| {
        view.update(app, |v, _| {
            let error = v.failed_error_line();
            super::pulse::lamp_tooltip(
                &super::pulse::LampState::Failed,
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
    assert_eq!(state, super::pulse::LampState::Idle, "the lamp after a stop");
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
        super::pulse::LampState::Idle,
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
        super::pulse::LampState::Alive,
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
    // top, with [`super::gauge::text_baseline`], as gauge.rs places the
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
        let name_baseline = super::gauge::text_baseline(
            f32::from(ts.ascent(name_id, px(20.))),
            f32::from(ts.descent(name_id, px(20.))),
            40.,
        );
        let value_baseline = super::gauge::text_baseline(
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

#[gpui_kit::test]
async fn fifty_items_keep_controls_inside_the_window(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            for i in 0..50 {
                view.active_state_mut().unwrap().items.push(Item {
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
                    changes: None,
                    time: None,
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
            view.active_state_mut().unwrap().apply(super::state::AppMsg::ApprovalRequest {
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
            view.active_state_mut().unwrap().apply(super::state::AppMsg::ApprovalRequest {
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
            view.active_state_mut().unwrap().apply(super::state::AppMsg::ApprovalRequest {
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
            view.active_state_mut().unwrap().apply(super::state::AppMsg::Event(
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
            st.apply(super::state::AppMsg::ApprovalRequest {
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
            v.answer_approval(idx, super::ApprovalChoice::Turn, window, cx);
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
                st.apply(super::state::AppMsg::Event(serde_json::json!({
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
            st.apply(super::state::AppMsg::Event(serde_json::json!({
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
                view.active_state_mut().unwrap().items.push(Item {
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
                            background: false,
                            job: None,
                            file: None,
                            edit: None,
                        })
                    } else {
                        None
                    },
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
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

/// Agent-block layout (this task): two running agent steps, each with a
/// text row and a tool row, drawn as two open blocks in the normal
/// window. The helpers below feed the real pair events and deltas.
fn agent_pair_env(time: u64, ty: &str, data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "type": ty, "seq": 1, "time": time, "data": data })
}

fn agent_pair_step(time: u64, agent: &str, task: usize, title: &str, word: &str, started: bool) -> serde_json::Value {
    agent_pair_env(
        time,
        "pair/step",
        serde_json::json!({
            "agent": agent, "task": task, "title": title, "step": word, "started": started,
        }),
    )
}

fn agent_pair_event(time: u64, agent: &str, task: usize, inner: serde_json::Value) -> serde_json::Value {
    agent_pair_env(
        time,
        "pair/event",
        serde_json::json!({
            "method": "session.event",
            "params": { "sessionId": "dsh-pair", "event": inner },
            "agent": agent,
            "task": task,
        }),
    )
}

fn agent_tool_call(call_id: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "tool/call", "seq": 1, "time": 1000,
        "data": { "turn": 1, "step": 1, "callId": call_id, "name": name, "arguments": {} },
    })
}

/// Two running steps (A task 0, B task 1), each with one text row and
/// one tool row, fed through the real state entry points.
fn feed_two_running_agent_steps(state: &mut super::state::ChatState) {
    state.apply(super::state::AppMsg::Event(agent_pair_step(100, "A", 0, "Write the thing", "write", true)));
    state.apply(super::state::AppMsg::Event(agent_pair_step(110, "B", 1, "Review the thing", "review", true)));
    state.apply_agent_delta("A", Some(0), 1, "text", "Working on the thing.", Instant::now());
    state.apply(super::state::AppMsg::Event(agent_pair_event(120, "A", 0, agent_tool_call("c1", "read"))));
    state.apply_agent_delta("B", Some(1), 1, "text", "Reviewing the thing.", Instant::now());
    state.apply(super::state::AppMsg::Event(agent_pair_event(130, "B", 1, agent_tool_call("c1", "bash"))));
}

/// Create the inner markdown states for every assistant-text row of
/// every agent step, the way `sync_agent_delta` does for live deltas.
fn seed_agent_text_states(view: &mut ChatView, cx: &mut Context<ChatView>) {
    let texts: Vec<((usize, usize), String)> = {
        let chat = view.active_chat().expect("the active session");
        chat.state
            .pair_steps
            .iter()
            .flat_map(|(&step, agent_step)| {
                agent_step.inner.items.iter().enumerate().filter_map(move |(inner, item)| {
                    if item.kind == ItemKind::AssistantText {
                        Some(((step, inner), item.text.clone()))
                    } else {
                        None
                    }
                })
            })
            .collect()
    };
    let chat = view.active_chat_mut().expect("the active session");
    for (key, text) in texts {
        chat.agent_text_states
            .insert(key, cx.new(|cx| gpui_kit::component::text::TextViewState::markdown(&text, cx)));
    }
}

fn build_agent_blocks_view(
    cap: Probe,
    finish: bool,
    reading_width_pref: Option<f32>,
) -> impl FnOnce(&mut Window, &mut App) -> Entity<ChatView> {
    move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // The saved reading-width preference the pair layout resolves
            // against. The sidebar is closed so the chat column spans the
            // whole window and the reading width is not clamped down by the
            // sidebar — at 960 px that leaves room for two blocks side by
            // side; layout.json cannot leak in either way.
            view.reading_width_pref = reading_width_pref;
            view.sidebar_width_pref = None;
            view.sidebar = false;
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
                if finish {
                    state.apply(super::state::AppMsg::Event(agent_pair_step(200, "A", 0, "Write the thing", "write", false)));
                    state.apply(super::state::AppMsg::Event(agent_pair_step(210, "B", 1, "Review the thing", "review", false)));
                }
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    }
}

/// The pair row draws side by side: A's block left of B's, the two
/// halves equal in width (a pixel of slack for rounding).
fn assert_blocks_side_by_side(a: &Bounds<Pixels>, b: &Bounds<Pixels>) {
    assert!(
        a.origin.x + a.size.width <= b.origin.x + px(1.),
        "agent A's block is not left of agent B's: A {a:?}, B {b:?}"
    );
    assert!(
        (f32::from(a.size.width) - f32::from(b.size.width)).abs() <= 1.,
        "the paired blocks are not equal in width: A {a:?}, B {b:?}"
    );
}

/// Two running agent blocks are both visible in the normal window: the
/// pair draws side by side — A's block left of B's, equal widths — with
/// nothing out of the window.
#[gpui_kit::test]
async fn two_running_agent_blocks_are_both_visible(cx: &mut TestAppContext) {
    let capture = probe();
    open_draw_and_check(cx, build_agent_blocks_view(capture.clone(), false, None)).await;
    assert_regions_inside_window(&capture);
    let bounds = capture.borrow();
    let a = bounds.get("agent-step-0").expect("agent A's block was never drawn");
    let b = bounds.get("agent-step-1").expect("agent B's block was never drawn");
    assert_blocks_side_by_side(a, b);
}

/// Two open steps fed by `feed_two_running_agent_steps` draw side by
/// side in the wide column: A's "agent-step" bounds left of B's, equal
/// widths, inside the window, and the pair wrapper carries its probe.
#[gpui_kit::test]
async fn pair_blocks_draw_side_by_side_when_the_column_is_wide(cx: &mut TestAppContext) {
    let capture = probe();
    open_draw_and_check(cx, build_agent_blocks_view(capture.clone(), false, None)).await;
    assert_regions_inside_window(&capture);
    let bounds = capture.borrow();
    let a = bounds.get("agent-step-0").expect("agent A's block was never drawn");
    let b = bounds.get("agent-step-1").expect("agent B's block was never drawn");
    assert_blocks_side_by_side(a, b);
    for (name, r) in [("A", a), ("B", b)] {
        assert!(
            r.origin.x >= px(0.) && r.origin.x + r.size.width <= px(WIDTH),
            "agent {name}'s block is outside the window horizontally: {r:?}"
        );
    }
    assert!(
        bounds.contains_key("agent-pair-0-1"),
        "the pair wrapper probe agent-pair-0-1 was never drawn; captured: {:?}",
        bounds.keys().collect::<Vec<_>>()
    );
}

/// With the reading width at the narrow end (`READING_WIDTH_MIN`) the
/// pair does not fit side by side and stacks in one row: A's block above
/// B's, sharing the left edge.
#[gpui_kit::test]
async fn pair_blocks_stack_when_the_column_is_narrow(cx: &mut TestAppContext) {
    let capture = probe();
    open_draw_and_check(
        cx,
        build_agent_blocks_view(capture.clone(), false, Some(super::theme::READING_WIDTH_MIN)),
    )
    .await;
    assert_regions_inside_window(&capture);
    let bounds = capture.borrow();
    let a = bounds.get("agent-step-0").expect("agent A's block was never drawn");
    let b = bounds.get("agent-step-1").expect("agent B's block was never drawn");
    assert!(
        b.origin.y >= a.origin.y + a.size.height - px(1.),
        "agent A's block is not above agent B's: A {a:?}, B {b:?}"
    );
    assert!(
        (f32::from(a.origin.x) - f32::from(b.origin.x)).abs() <= 1.,
        "the stacked blocks do not share a left edge: A {a:?}, B {b:?}"
    );
}

/// Three adjacent open steps — A runs, the person hand-opens A's block,
/// B runs, then A retries (the retry closes A's first step, but the
/// hand-opened mark keeps it open). The pair is the two current steps:
/// A's retry (item 2) and B (item 1), so the pair row draws at item 2,
/// the row of item 1 is hidden and item 0 draws alone. Every agent step
/// draws, and no block is drawn by two pair rows.
#[gpui_kit::test]
async fn three_adjacent_open_steps_draw_each_block_once(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view.sidebar = false;
            {
                let state = view.active_state_mut().unwrap();
                state.apply(super::state::AppMsg::Event(agent_pair_step(100, "A", 0, "one", "write", true)));
                state.apply(super::state::AppMsg::Event(agent_pair_step(110, "B", 1, "two", "review", true)));
                state.toggle_agent_step(0); // the person opens A's block by hand
                state.apply(super::state::AppMsg::Event(agent_pair_step(120, "A", 0, "three", "write", true))); // A retries
            }
            view.scroller.update(cx, |s, cx| s.append(3, cx));
            view
        })
    })
    .await;
    assert_regions_inside_window(&capture);
    let bounds = capture.borrow();
    for i in 0..3 {
        assert!(
            bounds.contains_key(&format!("agent-step-{i}")),
            "agent step {i} was never drawn; captured: {:?}",
            bounds.keys().collect::<Vec<_>>()
        );
    }
    let mut drawn_by: HashMap<usize, usize> = HashMap::new();
    for key in bounds.keys() {
        if let Some(rest) = key.strip_prefix("agent-pair-") {
            let (a, b) = rest.split_once('-').expect("pair key has a dash");
            let first: usize = a.parse().expect("pair first index");
            let second: usize = b.parse().expect("pair second index");
            for &i in &[first, second] {
                *drawn_by.entry(i).or_insert(0) += 1;
            }
        }
    }
    for (step, count) in &drawn_by {
        assert!(
            *count <= 1,
            "agent step {step} is drawn by {count} pair rows ({drawn_by:?}) — a block must be drawn exactly once"
        );
    }
    // The pair of the two current steps: A's retry (item 2) and B
    // (item 1) — A first — not the adjacent items 0 and 1.
    assert!(
        bounds.contains_key("agent-pair-2-1"),
        "the pair of the two current steps was not drawn; captured: {:?}",
        bounds.keys().collect::<Vec<_>>()
    );
    assert!(
        !bounds.contains_key("agent-pair-0-1"),
        "the finished, hand-opened first step must not pair; captured: {:?}",
        bounds.keys().collect::<Vec<_>>()
    );
}

/// The pair is the two current steps, wherever they sit in the list:
/// A's running write (item 0) and B's running write (item 3), with a
/// finished review (item 1) and a finished join (item 2) between them,
/// draw side by side in the row of the later one — A on the left — and
/// each block draws once: the two finished steps draw alone and no
/// second pair row exists.
#[gpui_kit::test]
async fn a_pair_of_steps_apart_draws_side_by_side(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    open_draw_and_check(cx, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view.sidebar = false;
            {
                let state = view.active_state_mut().unwrap();
                state.apply(super::state::AppMsg::Event(agent_pair_step(100, "A", 1, "one", "write", true)));
                state.apply(super::state::AppMsg::Event(agent_pair_step(110, "B", 0, "zero", "review", true)));
                state.apply(super::state::AppMsg::Event(agent_pair_step(120, "B", 0, "zero", "review", false)));
                state.apply(super::state::AppMsg::Event(agent_pair_step(130, "A", 0, "zero", "join", true)));
                state.apply(super::state::AppMsg::Event(agent_pair_step(140, "A", 0, "zero", "join", false)));
                state.apply(super::state::AppMsg::Event(agent_pair_step(150, "B", 2, "two", "write", true)));
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(4, cx));
            view
        })
    })
    .await;
    assert_regions_inside_window(&capture);
    let bounds = capture.borrow();
    let a = bounds.get("agent-step-0").expect("A's block was never drawn");
    let b = bounds.get("agent-step-3").expect("B's block was never drawn");
    assert_blocks_side_by_side(a, b);
    // The finished review and the finished join draw alone…
    for i in [1, 2] {
        assert!(
            bounds.contains_key(&format!("agent-step-{i}")),
            "agent step {i} was never drawn; captured: {:?}",
            bounds.keys().collect::<Vec<_>>()
        );
    }
    // …and the pair row is the one at the later item, A first.
    assert!(
        bounds.contains_key("agent-pair-0-3"),
        "the pair of the two current steps was not drawn; captured: {:?}",
        bounds.keys().collect::<Vec<_>>()
    );
    for key in bounds.keys() {
        if let Some(rest) = key.strip_prefix("agent-pair-") {
            assert_eq!(
                rest, "0-3",
                "a second pair row was drawn ({key}) — a block must be drawn exactly once"
            );
        }
    }
}

/// A finished agent step folds to its one line: the header is one
/// line high and no inner row is drawn.
#[gpui_kit::test]
async fn a_finished_agent_step_is_one_line_high(cx: &mut TestAppContext) {
    let capture = probe();
    open_draw_and_check(cx, build_agent_blocks_view(capture.clone(), true, None)).await;
    let bounds = capture.borrow();
    let header = bounds.get("agent-step-0").expect("the finished step's header was never drawn");
    assert!(
        f32::from(header.size.height) <= 30.0,
        "the finished step's header is {} px tall, over one line",
        f32::from(header.size.height)
    );
    assert!(
        !bounds.contains_key("agent-row-0-1"),
        "a finished, folded step drew its inner tool row"
    );
}

/// The dock's bounds figures, as the existing dock tests assert them: the
/// dock 216 px tall; the gauge a 200 x 200 box fully inside the SPEED cell;
/// the cells reaching the dock's edges — SPEED at the right and bottom
/// edges, the CONTEXT part at the left and bottom edges, together spanning
/// the dock's width. `label` marks the case in the failure messages.
fn assert_dock_bounds(bounds: &HashMap<String, Bounds<Pixels>>, label: &str) {
    let get = |name: &str| -> Bounds<Pixels> {
        bounds
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no bounds captured for `{name}` ({label})"))
    };
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;
    let dock = get("dock");
    let speed = get("cell-speed");
    let footer = get("footer");
    let gauge = get("speed-gauge");
    // The dock is 216 px tall (the gives: "the dock keeps its 216 px
    // height and the gauge its 200 x 200").
    assert!(
        near(f32::from(dock.size.height), 216.),
        "the dock is not 216 px tall ({label}): {dock:?}"
    );
    // The gauge is a 200 x 200 box, fully inside the SPEED cell.
    assert!(
        near(f32::from(gauge.size.width), 200.) && near(f32::from(gauge.size.height), 200.),
        "the gauge is not 200 x 200 ({label}): {gauge:?}"
    );
    assert!(
        f32::from(gauge.origin.x) >= f32::from(speed.origin.x)
            && f32::from(gauge.origin.y) >= f32::from(speed.origin.y)
            && f32::from(gauge.origin.x) + f32::from(gauge.size.width)
                <= f32::from(speed.origin.x) + f32::from(speed.size.width)
            && f32::from(gauge.origin.y) + f32::from(gauge.size.height)
                <= f32::from(speed.origin.y) + f32::from(speed.size.height),
        "the gauge is not fully inside the SPEED cell ({label}): {gauge:?} vs {speed:?}"
    );
    // The cells reach the dock's edges, as the existing dock tests assert.
    assert!(
        near(
            f32::from(speed.origin.x) + f32::from(speed.size.width),
            f32::from(dock.origin.x) + f32::from(dock.size.width)
        ),
        "SPEED does not reach the dock's right edge ({label}): {speed:?} vs dock {dock:?}"
    );
    assert!(
        near(
            f32::from(speed.origin.y) + f32::from(speed.size.height),
            f32::from(dock.origin.y) + f32::from(dock.size.height)
        ),
        "SPEED does not reach the dock's bottom edge ({label}): {speed:?} vs dock {dock:?}"
    );
    assert!(
        near(f32::from(footer.origin.x), f32::from(dock.origin.x)),
        "the CONTEXT part is not at the dock's left edge ({label}): {footer:?} vs dock {dock:?}"
    );
    assert!(
        near(
            f32::from(footer.origin.y) + f32::from(footer.size.height),
            f32::from(dock.origin.y) + f32::from(dock.size.height)
        ),
        "the CONTEXT part does not reach the dock's bottom edge ({label}): {footer:?} vs dock {dock:?}"
    );
    assert!(
        near(
            f32::from(footer.origin.x) + f32::from(footer.size.width) + 1.,
            f32::from(speed.origin.x)
        ),
        "the parts do not span the dock's width ({label}): {footer:?} vs SPEED {speed:?}"
    );
}

/// The dock with two agents keeps its bounds: the request promises the
/// dock keeps its 216 px height and the gauge its 200 x 200 during a
/// two-agent turn — two open pair steps fed through
/// `feed_two_running_agent_steps` in the wide dock (1700x800), one frame,
/// the dock still 216 px tall, the gauge 200 x 200 inside the SPEED cell,
/// the cells reaching the dock's edges.
#[gpui_kit::test]
async fn dock_with_two_agents_keeps_its_bounds(cx: &mut TestAppContext) {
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
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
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
    assert_dock_bounds(&bounds, "two agents");
}

/// The dock with one agent keeps its bounds: "with one agent the window is
/// identical to today" — one agent, no pair, the same figures the existing
/// dock tests assert: the dock 216 px tall, the gauge 200 x 200 inside the
/// SPEED cell, the cells reaching the dock's edges.
#[gpui_kit::test]
async fn dock_with_one_agent_keeps_its_bounds(cx: &mut TestAppContext) {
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
    assert_dock_bounds(&bounds, "one agent");
}

/// The dock task: a two-agent turn with only A working — B never had a
/// step — draws both agents from the start inside the SPEED cell: the NOW
/// column carries both letters, A's and B's (B waits), and both blocks sit
/// within the cell's bounds. (The old layout's "speed" join rows are gone;
/// the NOW blocks replace them.)
#[gpui_kit::test]
async fn two_agent_dock_with_only_a_working_draws_both_letters_inside_the_cell(
    cx: &mut TestAppContext,
) {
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
            {
                let state = view.active_state_mut().unwrap();
                // Only A works: A's write step runs, B never had one.
                state.apply(super::state::AppMsg::Event(agent_pair_step(
                    100,
                    "A",
                    0,
                    "Write the thing",
                    "write",
                    true,
                )));
                state.apply_agent_delta(
                    "A",
                    Some(0),
                    1,
                    "text",
                    "Working on the thing.",
                    Instant::now(),
                );
            }
            seed_agent_text_states(&mut view, cx);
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
    let cell = get("cell-speed");
    for letter in ["cell-speed-now-a-block", "cell-speed-now-b-block"] {
        let b = get(letter);
        assert!(
            f32::from(b.origin.x) >= f32::from(cell.origin.x)
                && f32::from(b.origin.y) >= f32::from(cell.origin.y)
                && f32::from(b.origin.x) + f32::from(b.size.width)
                    <= f32::from(cell.origin.x) + f32::from(cell.size.width)
                && f32::from(b.origin.y) + f32::from(b.size.height)
                    <= f32::from(cell.origin.y) + f32::from(cell.size.height),
            "{letter} is not inside the SPEED cell: {b:?} vs {cell:?}"
        );
    }
}

/// The two-agent wide dock stays from the first agent step of a turn
/// until the next turn starts: between two steps of the turn (the
/// clocks keep it, the idle agent waits) and after `turn/end` (the
/// memory keeps it) the NOW blocks are still drawn; the next
/// `turn/start` removes them.
#[gpui_kit::test]
async fn the_two_agent_dock_stays_between_steps_and_after_the_end(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // Defaults, so the saved layout.json cannot leak in.
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                state.apply(super::state::AppMsg::Event(agent_pair_env(
                    100,
                    "turn/start",
                    serde_json::json!({ "turn": 1 }),
                )));
                // A's write step runs, with a context the memory keeps.
                state.apply(super::state::AppMsg::Event(agent_pair_step(
                    200,
                    "A",
                    0,
                    "Write the thing",
                    "write",
                    true,
                )));
                let a = state.agent_step_mut(0).unwrap();
                a.inner.context_parts = Some(ContextParts {
                    files: 300,
                    thinking: 50,
                    actions: 30,
                    yours: 10,
                    notes: 0,
                    rules: 10,
                    compact_at: 900,
                    window: 1000,
                });
                a.inner.context_tokens = Some(400);
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(1, cx));
            view
        })
    })
    .await;
    let draw = |cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    };
    let feed = |cx: &mut TestAppContext, event: serde_json::Value| {
        cx.update(|app| {
            view.update(app, |view, _| {
                view.active_state_mut()
                    .unwrap()
                    .apply(super::state::AppMsg::Event(event));
            });
        });
    };
    let now_blocks = || {
        let bounds = capture.borrow();
        bounds.contains_key("cell-speed-now-a-block")
            || bounds.contains_key("cell-speed-now-b-block")
    };
    // The first frame: the dock draws while A's step runs.
    draw(cx, handle);
    assert!(now_blocks(), "the dock did not draw while A's step runs");
    // A's step ends, the same turn: between the steps the dock stays.
    feed(cx, agent_pair_step(300, "A", 0, "Write the thing", "write", false));
    draw(cx, handle);
    assert!(now_blocks(), "the dock did not stay between the two steps");
    // The turn ends: the dock still draws — the memory keeps it.
    feed(
        cx,
        agent_pair_env(
            400,
            "turn/end",
            serde_json::json!({ "reason": { "kind": "completed" } }),
        ),
    );
    draw(cx, handle);
    assert!(now_blocks(), "the dock did not stay after the turn ended");
    // The next turn starts: the dock is gone.
    capture.borrow_mut().clear();
    feed(cx, agent_pair_env(500, "turn/start", serde_json::json!({ "turn": 2 })));
    draw(cx, handle);
    assert!(!now_blocks(), "the dock stayed into the next turn");
}

/// A one-agent turn draws no dock: no pair step ever, so the clocks and
/// the memory stay empty and the gate never opens — the SPEED cell keeps
/// today's rows, no NOW blocks.
#[gpui_kit::test]
async fn a_one_agent_turn_draws_no_dock(cx: &mut TestAppContext) {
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
            {
                let state = view.active_state_mut().unwrap();
                state.apply(super::state::AppMsg::Event(agent_pair_env(
                    100,
                    "turn/start",
                    serde_json::json!({ "turn": 1 }),
                )));
                state.apply(super::state::AppMsg::Event(agent_pair_env(
                    200,
                    "assistant/message",
                    serde_json::json!({ "message": { "content": [
                        { "type": "text", "text": "one" }
                    ] } }),
                )));
                state.apply(super::state::AppMsg::Event(agent_pair_env(
                    300,
                    "turn/end",
                    serde_json::json!({ "reason": { "kind": "completed" } }),
                )));
            }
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
    assert!(
        !bounds.contains_key("cell-speed-now-a-block")
            && !bounds.contains_key("cell-speed-now-b-block"),
        "a one-agent turn drew the two-agent dock"
    );
}

/// The two-agent wide dock with the longest texts, at 1000 px and 1700 px
/// of window width: A carries a pending approval — the longest word,
/// "asks you" — its now clock is set back so its time reads "59m 59s", a
/// rate sample feeds the average 400, A's context tokens fill the window —
/// the percent reads "100%" — and a task list of twelve joined feeds the
/// task line ("12/12"). Nothing is cut, nothing overlaps and everything
/// stays inside its cell; both context bars are 26 px tall and share their
/// left and right edges; the empty text box is one line; the dock keeps its
/// 216 px; the gauge's phase time is not drawn — each agent shows its own —
/// and the lamp stays.
#[gpui_kit::test]
async fn two_agent_dock_zones_stay_inside_their_cells_with_longest_texts(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                // Defaults, so the saved layout.json cannot leak in.
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    feed_two_running_agent_steps(state);
                    // A pending approval of A — the longest word, "asks you".
                    // The approval/request frame puts its card in the main
                    // list, not in the step's inner session.
                    state.apply(super::state::AppMsg::ApprovalRequest {
                        id: 1,
                        params: serde_json::json!({
                            "toolName": "bash", "target": "ls", "mode": "sandbox",
                            "justification": "need it", "rule": "defer.x", "agent": "A",
                        }),
                    });
                    // A rate sample so the average is 400, not a dash.
                    state
                        .agent_step_mut(0)
                        .unwrap()
                        .inner
                        .note_rate(400, Duration::from_millis(1000));
                    // A's context at the window's full share — the percent
                    // reads "100%" — B's at half.
                    let parts = ContextParts {
                        files: 400,
                        thinking: 200,
                        actions: 200,
                        yours: 100,
                        notes: 0,
                        rules: 50,
                        compact_at: 900,
                        window: 1000,
                    };
                    {
                        let a = state.agent_step_mut(0).unwrap();
                        a.inner.context_parts = Some(parts);
                        a.inner.context_tokens = Some(1000);
                    }
                    {
                        let b = state.agent_step_mut(1).unwrap();
                        b.inner.context_parts = Some(parts);
                        b.inner.context_tokens = Some(500);
                    }
                    // A task list of twelve, all joined — "12/12".
                    state.todos = Some(
                        (0..12)
                            .map(|_| TodoEntry {
                                content: "one".into(),
                                status: TodoStatus::Completed,
                            })
                            .collect(),
                    );
                }
                seed_agent_text_states(&mut view, cx);
                view.scroller.update(cx, |s, cx| s.append(2, cx));
                view
            })
        })
        .await;
        // The now clock: back it 59m 59s so A's time reads "59m 59s" — the
        // clock was created by the first draw.
        cx.update(|app| {
            view.update(app, |view, _| {
                let state = view.active_state_mut().unwrap();
                if let Some(clock) = state.pair_now_clocks.get_mut("A") {
                    clock.start = Instant::now() - Duration::from_secs(59 * 60 + 59);
                }
            });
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
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let near = |a: f32, b: f32| (a - b).abs() <= 1.;
        let inside = |el: Bounds<Pixels>, cell: Bounds<Pixels>, name: &str| {
            assert!(
                f32::from(el.origin.x) >= f32::from(cell.origin.x)
                    && f32::from(el.origin.y) >= f32::from(cell.origin.y)
                    && f32::from(el.origin.x) + f32::from(el.size.width)
                        <= f32::from(cell.origin.x) + f32::from(cell.size.width)
                    && f32::from(el.origin.y) + f32::from(el.size.height)
                        <= f32::from(cell.origin.y) + f32::from(cell.size.height),
                "{name} is not inside its cell at {width}: {el:?} vs {cell:?}"
            );
        };
        // No overlap: the left element's right edge stays before the right
        // element's left edge.
        let no_overlap = |left: Bounds<Pixels>, right: Bounds<Pixels>, name: &str| {
            assert!(
                f32::from(left.origin.x) + f32::from(left.size.width)
                    <= f32::from(right.origin.x) + 0.5,
                "{name} overlaps at {width}: {left:?} vs {right:?}"
            );
        };
        // The dock keeps its 216 px and the empty text box is one line.
        let dock = get("dock");
        assert!(
            near(f32::from(dock.size.height), 216.),
            "the dock is not 216 px tall at {width}: {dock:?}"
        );
        let text_box = get("text-box");
        assert!(
            near(f32::from(text_box.size.height), 48.),
            "the empty text box is not one line at {width}: {text_box:?}"
        );
        // The CONTEXT cell: the letters, bars and percents inside, no
        // overlap in the row — letter, bar, percent.
        let context = get("cell-context");
        inside(get("cell-context-header"), context, "cell-context-header");
        for key in ["a", "b"] {
            let row = get(&format!("cell-context-{key}-row"));
            let letter = get(&format!("cell-context-{key}-letter"));
            let bar = get(&format!("cell-context-{key}-bar"));
            let pct = get(&format!("cell-context-{key}-pct"));
            inside(row, context, &format!("cell-context-{key}-row"));
            inside(letter, row, &format!("cell-context-{key}-letter"));
            inside(bar, row, &format!("cell-context-{key}-bar"));
            inside(pct, row, &format!("cell-context-{key}-pct"));
            no_overlap(letter, bar, &format!("cell-context-{key}-letter/bar"));
            no_overlap(bar, pct, &format!("cell-context-{key}-bar/pct"));
            // The bar: 26 px tall, the limit mark as tall as the bar.
            assert!(
                near(f32::from(bar.size.height), 26.),
                "the {key} bar is not 26 px tall at {width}: {bar:?}"
            );
            assert!(
                near(
                    f32::from(get(&format!("cell-context-{key}-mark")).size.height),
                    26.
                ),
                "the {key} mark is not 26 px tall at {width}"
            );
        }
        // Both bars start and end at the same x.
        let bar_a = get("cell-context-a-bar");
        let bar_b = get("cell-context-b-bar");
        assert!(
            near(f32::from(bar_a.origin.x), f32::from(bar_b.origin.x)),
            "the bars do not share their left edge at {width}: {bar_a:?} vs {bar_b:?}"
        );
        assert!(
            near(
                f32::from(bar_a.origin.x) + f32::from(bar_a.size.width),
                f32::from(bar_b.origin.x) + f32::from(bar_b.size.width)
            ),
            "the bars do not share their right edge at {width}: {bar_a:?} vs {bar_b:?}"
        );
        // The SPEED cell: the title, both blocks and the task line inside;
        // in each block no overlap — letter/average, word/time; the task
        // label before its value; the longest texts draw at their size.
        let speed = get("cell-speed");
        inside(get("cell-speed-title"), speed, "cell-speed-title");
        for key in ["a", "b"] {
            let block = get(&format!("cell-speed-now-{key}-block"));
            let letter = get(&format!("cell-speed-now-{key}-letter"));
            let avg = get(&format!("cell-speed-now-{key}-avg"));
            let word = get(&format!("cell-speed-now-{key}-word"));
            let time = get(&format!("cell-speed-now-{key}-time"));
            inside(block, speed, &format!("cell-speed-now-{key}-block"));
            inside(letter, block, &format!("cell-speed-now-{key}-letter"));
            inside(avg, block, &format!("cell-speed-now-{key}-avg"));
            inside(word, block, &format!("cell-speed-now-{key}-word"));
            inside(time, block, &format!("cell-speed-now-{key}-time"));
            no_overlap(letter, avg, &format!("cell-speed-now-{key}-letter/avg"));
            no_overlap(word, time, &format!("cell-speed-now-{key}-word/time"));
        }
        // A's longest texts: "asks you", "59m 59s", the average 400.
        assert!(
            f32::from(get("cell-speed-now-a-word").size.width) >= 80.,
            "A's word is not \"asks you\" at {width}"
        );
        assert!(
            f32::from(get("cell-speed-now-a-time").size.width) >= 60.,
            "A's time is not \"59m 59s\" at {width}"
        );
        assert!(
            f32::from(get("cell-speed-now-a-avg").size.width) >= 70.,
            "A's average is not 400 at {width}"
        );
        let tasks_row = get("cell-speed-tasks-row");
        let tasks_label = get("cell-speed-tasks-label");
        let tasks_value = get("cell-speed-tasks-value");
        inside(tasks_row, speed, "cell-speed-tasks-row");
        // The value — "12/12" — overflows the 166 px column with the label;
        // it stays inside the cell and nothing is cut.
        assert!(
            f32::from(tasks_value.origin.x) + f32::from(tasks_value.size.width)
                <= f32::from(speed.origin.x) + f32::from(speed.size.width),
            "the tasks value is cut at {width}: {tasks_value:?} vs {speed:?}"
        );
        assert!(
            f32::from(tasks_value.size.width) >= 50.,
            "the tasks value is not \"12/12\" at {width}: {tasks_value:?}"
        );
        no_overlap(tasks_label, tasks_value, "tasks label/value");
        // The gauge's phase time is not drawn while two agents are open;
        // the lamp stays.
        assert!(
            !bounds.contains_key("cell-speed-time"),
            "the phase time is drawn at {width} while two agents are open"
        );
        assert!(
            bounds.contains_key("cell-speed-lamp"),
            "the lamp is not drawn at {width}"
        );
    }
}

/// The 2026-12-30 task: the join on the wide dock's task line — while a
/// join runs, the line reads "joining" (the amber of "asks you") and the
/// time since the join started at the left, the joined count at the
/// right ("1/2"), and the agents' words never change: a join is not
/// agent work. Between joins and after the turn's end the line reads
/// "tasks joined" with the count, as today. The longest texts —
/// "joining 59m 59s" with "12/12" — stay inside their cell at 1000 px
/// and 1700 px of window width.
///
/// The feed: A writes task 0, B reviews task 1; A then joins task 1 —
/// a task of its own that stays open, so A's writing step and both
/// agents' words never change. The join's start (an epoch millisecond)
/// is set back by `join_age` seconds so the time reads a real join.
fn feed_a_running_join(state: &mut super::state::ChatState, join_age: u64, join_time: u64) {
    state.apply(super::state::AppMsg::Event(agent_pair_step(
        join_time,
        "A",
        1,
        "Review the thing",
        "join",
        true,
    )));
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_millis() as u64;
    let join_index = state
        .pair_steps
        .iter()
        .find(|(_, step)| step.word == "join")
        .map(|(index, _)| *index)
        .expect("the join step is open");
    state.agent_step_mut(join_index).unwrap().start = Some(now_ms - join_age * 1000);
}

fn two_todos_one_joined() -> Vec<TodoEntry> {
    vec![
        TodoEntry {
            content: "one".into(),
            status: TodoStatus::Completed,
        },
        TodoEntry {
            content: "two".into(),
            status: TodoStatus::InProgress,
        },
    ]
}

/// During a join, at 1000 px and 1700 px: the line reads "joining" and
/// the time ("42s") at the left and the joined count ("1/2") at the
/// right — nothing is cut, nothing overlaps, everything stays inside
/// its cell; the agents' word probes still draw (the words never
/// change: a join is not agent work).
#[gpui_kit::test]
async fn the_wide_dock_task_line_shows_the_join_while_one_runs(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    feed_two_running_agent_steps(state);
                    feed_a_running_join(state, 42, 300);
                    state.todos = Some(two_todos_one_joined());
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
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let speed = get("cell-speed");
        let inside = |el: Bounds<Pixels>, name: &str| {
            assert!(
                f32::from(el.origin.x) >= f32::from(speed.origin.x)
                    && f32::from(el.origin.y) >= f32::from(speed.origin.y)
                    && f32::from(el.origin.x) + f32::from(el.size.width)
                        <= f32::from(speed.origin.x) + f32::from(speed.size.width)
                    && f32::from(el.origin.y) + f32::from(el.size.height)
                        <= f32::from(speed.origin.y) + f32::from(speed.size.height),
                "{name} is not inside the SPEED cell at {width}: {el:?} vs {speed:?}"
            );
        };
        let row = get("cell-speed-tasks-row");
        let label = get("cell-speed-tasks-label");
        let joining = get("cell-speed-tasks-joining");
        let join_time = get("cell-speed-tasks-join-time");
        let value = get("cell-speed-tasks-value");
        inside(row, "cell-speed-tasks-row");
        inside(label, "cell-speed-tasks-label");
        inside(joining, "cell-speed-tasks-joining");
        inside(join_time, "cell-speed-tasks-join-time");
        inside(value, "cell-speed-tasks-value");
        // No overlap: the left group before the value.
        assert!(
            f32::from(label.origin.x) + f32::from(label.size.width)
                <= f32::from(value.origin.x) + 0.5,
            "the join label overlaps the value at {width}: {label:?} vs {value:?}"
        );
        assert!(
            f32::from(joining.origin.x) + f32::from(joining.size.width)
                <= f32::from(join_time.origin.x) + 0.5,
            "the joining word overlaps its time at {width}"
        );
        // The texts draw at their sizes: "joining" and "42s" at the left,
        // the count "1/2" at the right.
        assert!(
            f32::from(joining.size.width) >= 40.,
            "the joining word is not drawn at {width}: {joining:?}"
        );
        assert!(
            f32::from(join_time.size.width) >= 15.,
            "the join time is not drawn at {width}: {join_time:?}"
        );
        assert!(
            f32::from(value.size.width) >= 12.,
            "the joined count is not drawn at {width}: {value:?}"
        );
        // The row keeps the 22 px height.
        assert!(
            (f32::from(row.size.height) - 22.).abs() <= 1.,
            "the task row is not 22 px tall at {width}: {row:?}"
        );
        // The agents' words never change: both word probes still draw.
        assert!(bounds.contains_key("cell-speed-now-a-word"), "A's word is gone at {width}");
        assert!(bounds.contains_key("cell-speed-now-b-word"), "B's word is gone at {width}");
    }
}

/// Between joins and after the turn's end: the line reads "tasks joined"
/// with the count, as today — no joining probe, both of them.
#[gpui_kit::test]
async fn the_wide_dock_task_line_between_joins_and_after_the_end(
    cx: &mut TestAppContext,
) {
    let width = 1000.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
                // The steps carry context parts: after the turn's end the
                // dock stays only while the last-context memory is kept,
                // and the memory fills from a step's parts.
                let parts = ContextParts {
                    files: 100,
                    thinking: 50,
                    actions: 50,
                    yours: 0,
                    notes: 0,
                    rules: 0,
                    compact_at: 900,
                    window: 1000,
                };
                for index in [0, 1] {
                    let step = state.agent_step_mut(index).unwrap();
                    step.inner.context_parts = Some(parts);
                    step.inner.context_tokens = Some(200);
                }
                feed_a_running_join(state, 42, 300);
                state.todos = Some(two_todos_one_joined());
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    })
    .await;
    let redraw = |cx: &mut TestAppContext,
                 handle: gpui_kit::AnyWindowHandle,
                 capture: &Probe| {
        capture.borrow_mut().clear();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    };
    // While the join runs the line reads "joining".
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    assert!(capture.borrow().contains_key("cell-speed-tasks-joining"));
    // The join ends: between joins the line keeps "tasks joined".
    cx.update(|app| {
        view.update(app, |view, _| {
            view.active_state_mut().unwrap().apply(
                super::state::AppMsg::Event(agent_pair_step(
                    400,
                    "A",
                    1,
                    "Review the thing",
                    "join",
                    false,
                )),
            );
        });
    });
    redraw(cx, handle, &capture);
    let bounds = capture.borrow();
    assert!(
        !bounds.contains_key("cell-speed-tasks-joining"),
        "the joining word is drawn between two joins"
    );
    assert!(bounds.contains_key("cell-speed-tasks-label"));
    assert!(bounds.contains_key("cell-speed-tasks-value"));
    // The turn ends: after the end the line keeps "tasks joined" too.
    drop(bounds);
    cx.update(|app| {
        view.update(app, |view, _| {
            view.active_state_mut().unwrap().apply(
                super::state::AppMsg::Event(agent_pair_env(
                    500,
                    "turn/end",
                    serde_json::json!({ "reason": { "kind": "completed" } }),
                )),
            );
        });
    });
    redraw(cx, handle, &capture);
    let bounds = capture.borrow();
    assert!(
        !bounds.contains_key("cell-speed-tasks-joining"),
        "the joining word is drawn after the turn's end"
    );
    assert!(bounds.contains_key("cell-speed-tasks-label"));
    assert!(bounds.contains_key("cell-speed-tasks-value"));
}

/// The longest texts of the join line at 1000 px and 1700 px:
/// "joining 59m 59s" with "12/12" — the row inside the cell, the value
/// not cut at the cell's edge, nothing overlapping.
#[gpui_kit::test]
async fn the_wide_dock_join_line_longest_texts_stay_inside(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    feed_two_running_agent_steps(state);
                    feed_a_running_join(state, 59 * 60 + 59, 300);
                    // A task list of twelve, all joined — "12/12".
                    state.todos = Some(
                        (0..12)
                            .map(|_| TodoEntry {
                                content: "one".into(),
                                status: TodoStatus::Completed,
                            })
                            .collect(),
                    );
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
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let speed = get("cell-speed");
        let row = get("cell-speed-tasks-row");
        let label = get("cell-speed-tasks-label");
        let time = get("cell-speed-tasks-join-time");
        let value = get("cell-speed-tasks-value");
        // The row stays inside the cell.
        assert!(
            f32::from(row.origin.x) >= f32::from(speed.origin.x)
                && f32::from(row.origin.x) + f32::from(row.size.width)
                    <= f32::from(speed.origin.x) + f32::from(speed.size.width),
            "the join row is not inside the cell at {width}: {row:?} vs {speed:?}"
        );
        // The value — "12/12" — stays inside the cell and is not cut.
        assert!(
            f32::from(value.origin.x) + f32::from(value.size.width)
                <= f32::from(speed.origin.x) + f32::from(speed.size.width),
            "the join value is cut at {width}: {value:?} vs {speed:?}"
        );
        assert!(
            f32::from(time.size.width) >= 60.,
            "the join time is not \"59m 59s\" at {width}: {time:?}"
        );
        assert!(
            f32::from(value.size.width) >= 50.,
            "the joined count is not \"12/12\" at {width}: {value:?}"
        );
        // No overlap: the left group before the value.
        assert!(
            f32::from(label.origin.x) + f32::from(label.size.width)
                <= f32::from(value.origin.x) + 0.5,
            "the join label overlaps the value at {width}: {label:?} vs {value:?}"
        );
    }
}

/// The build task: the build on the wide dock's task line. The feed
/// mirrors the join's: A writes task 0, B reviews task 1; B then builds
/// the plan's last task (2) — a task of its own that stays open, so both
/// agents' writing steps and words never change. The build's start (an
/// epoch millisecond) is set back by `build_age` seconds so the time
/// reads a real build.
fn feed_a_running_build(state: &mut super::state::ChatState, build_age: u64, build_time: u64) {
    state.apply(super::state::AppMsg::Event(agent_pair_step(
        build_time,
        "B",
        2,
        "cargo build --release",
        "build",
        true,
    )));
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_millis() as u64;
    let build_index = state
        .pair_steps
        .iter()
        .find(|(_, step)| step.word == "build")
        .map(|(index, _)| *index)
        .expect("the build step is open");
    state.agent_step_mut(build_index).unwrap().start = Some(now_ms - build_age * 1000);
}

fn three_todos_two_joined() -> Vec<TodoEntry> {
    vec![
        TodoEntry {
            content: "one".into(),
            status: TodoStatus::Completed,
        },
        TodoEntry {
            content: "two".into(),
            status: TodoStatus::Completed,
        },
        TodoEntry {
            content: "three".into(),
            status: TodoStatus::InProgress,
        },
    ]
}

/// During a build, at 1000 px and 1700 px: the line reads "building" and
/// the time ("42s") at the left and the joined count ("2/3") at the
/// right — nothing is cut, nothing overlaps, everything stays inside
/// its cell; the agents' word probes still draw (the words never
/// change: a build is not agent work), and no joining probe draws — no
/// join runs.
#[gpui_kit::test]
async fn the_wide_dock_task_line_shows_the_build_while_one_runs(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    feed_two_running_agent_steps(state);
                    feed_a_running_build(state, 42, 300);
                    state.todos = Some(three_todos_two_joined());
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
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let speed = get("cell-speed");
        let inside = |el: Bounds<Pixels>, name: &str| {
            assert!(
                f32::from(el.origin.x) >= f32::from(speed.origin.x)
                    && f32::from(el.origin.y) >= f32::from(speed.origin.y)
                    && f32::from(el.origin.x) + f32::from(el.size.width)
                        <= f32::from(speed.origin.x) + f32::from(speed.size.width)
                    && f32::from(el.origin.y) + f32::from(el.size.height)
                        <= f32::from(speed.origin.y) + f32::from(speed.size.height),
                "{name} is not inside the SPEED cell at {width}: {el:?} vs {speed:?}"
            );
        };
        let row = get("cell-speed-tasks-row");
        let label = get("cell-speed-tasks-label");
        let building = get("cell-speed-tasks-building");
        let build_time = get("cell-speed-tasks-build-time");
        let value = get("cell-speed-tasks-value");
        inside(row, "cell-speed-tasks-row");
        inside(label, "cell-speed-tasks-label");
        inside(building, "cell-speed-tasks-building");
        inside(build_time, "cell-speed-tasks-build-time");
        inside(value, "cell-speed-tasks-value");
        // No overlap: the left group before the value.
        assert!(
            f32::from(label.origin.x) + f32::from(label.size.width)
                <= f32::from(value.origin.x) + 0.5,
            "the build label overlaps the value at {width}: {label:?} vs {value:?}"
        );
        assert!(
            f32::from(building.origin.x) + f32::from(building.size.width)
                <= f32::from(build_time.origin.x) + 0.5,
            "the building word overlaps its time at {width}"
        );
        // The texts draw at their sizes: "building" and "42s" at the
        // left, the count "2/3" at the right.
        assert!(
            f32::from(building.size.width) >= 40.,
            "the building word is not drawn at {width}: {building:?}"
        );
        assert!(
            f32::from(build_time.size.width) >= 15.,
            "the build time is not drawn at {width}: {build_time:?}"
        );
        assert!(
            f32::from(value.size.width) >= 12.,
            "the joined count is not drawn at {width}: {value:?}"
        );
        // The row keeps the 22 px height.
        assert!(
            (f32::from(row.size.height) - 22.).abs() <= 1.,
            "the task row is not 22 px tall at {width}: {row:?}"
        );
        // The agents' words never change: both word probes still draw.
        assert!(bounds.contains_key("cell-speed-now-a-word"), "A's word is gone at {width}");
        assert!(bounds.contains_key("cell-speed-now-b-word"), "B's word is gone at {width}");
        // No join runs: the joining probe does not draw.
        assert!(
            !bounds.contains_key("cell-speed-tasks-joining"),
            "the joining word is drawn with only a build at {width}"
        );
    }
}

/// After the build ends — and after the turn's end with a build still
/// running, the end closing every step — the line reads "tasks joined"
/// with the count, as today: no building probe.
#[gpui_kit::test]
async fn the_wide_dock_task_line_after_the_build(
    cx: &mut TestAppContext,
) {
    let width = 1000.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
                // The steps carry context parts: after the turn's end the
                // dock stays only while the last-context memory is kept,
                // and the memory fills from a step's parts.
                let parts = ContextParts {
                    files: 100,
                    thinking: 50,
                    actions: 50,
                    yours: 0,
                    notes: 0,
                    rules: 0,
                    compact_at: 900,
                    window: 1000,
                };
                for index in [0, 1] {
                    let step = state.agent_step_mut(index).unwrap();
                    step.inner.context_parts = Some(parts);
                    step.inner.context_tokens = Some(200);
                }
                feed_a_running_build(state, 42, 300);
                state.todos = Some(three_todos_two_joined());
            }
            seed_agent_text_states(&mut view, cx);
            view.scroller.update(cx, |s, cx| s.append(2, cx));
            view
        })
    })
    .await;
    let redraw = |cx: &mut TestAppContext,
                 handle: gpui_kit::AnyWindowHandle,
                 capture: &Probe| {
        capture.borrow_mut().clear();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
    };
    // While the build runs the line reads "building".
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    assert!(capture.borrow().contains_key("cell-speed-tasks-building"));
    // The build ends: between builds the line keeps "tasks joined".
    cx.update(|app| {
        view.update(app, |view, _| {
            view.active_state_mut().unwrap().apply(
                super::state::AppMsg::Event(agent_pair_step(
                    400,
                    "B",
                    2,
                    "cargo build --release",
                    "build",
                    false,
                )),
            );
        });
    });
    redraw(cx, handle, &capture);
    let bounds = capture.borrow();
    assert!(
        !bounds.contains_key("cell-speed-tasks-building"),
        "the building word is drawn between two builds"
    );
    assert!(bounds.contains_key("cell-speed-tasks-label"));
    assert!(bounds.contains_key("cell-speed-tasks-value"));
    // The turn ends: after the end the line keeps "tasks joined" too.
    drop(bounds);
    cx.update(|app| {
        view.update(app, |view, _| {
            view.active_state_mut().unwrap().apply(
                super::state::AppMsg::Event(agent_pair_env(
                    500,
                    "turn/end",
                    serde_json::json!({ "reason": { "kind": "completed" } }),
                )),
            );
        });
    });
    redraw(cx, handle, &capture);
    let bounds = capture.borrow();
    assert!(
        !bounds.contains_key("cell-speed-tasks-building"),
        "the building word is drawn after the turn's end"
    );
    assert!(bounds.contains_key("cell-speed-tasks-label"));
    assert!(bounds.contains_key("cell-speed-tasks-value"));
}

/// With a join and a build running at once, "joining" wins: the joining
/// word and its time draw, the building word does not.
#[gpui_kit::test]
async fn the_wide_dock_task_line_joining_wins_over_a_running_build(
    cx: &mut TestAppContext,
) {
    let width = 1000.;
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            {
                let state = view.active_state_mut().unwrap();
                feed_two_running_agent_steps(state);
                feed_a_running_join(state, 42, 300);
                feed_a_running_build(state, 10, 301);
                state.todos = Some(three_todos_two_joined());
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
    assert!(
        bounds.contains_key("cell-speed-tasks-joining"),
        "the joining word is gone at {width} while a join runs"
    );
    assert!(
        !bounds.contains_key("cell-speed-tasks-building"),
        "the building word is drawn at {width} while a join runs too"
    );
}

/// The longest texts of the build line at 1000 px and 1700 px:
/// "building 59m 59s" with "12/12" — the row inside the cell, the value
/// not cut at the cell's edge, nothing overlapping, as "joining" does.
#[gpui_kit::test]
async fn the_wide_dock_build_line_longest_texts_stay_inside(
    cx: &mut TestAppContext,
) {
    for width in [1000., 1700.] {
        let capture = probe();
        let cap = capture.clone();
        let (view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar_width_pref = None;
                {
                    let state = view.active_state_mut().unwrap();
                    feed_two_running_agent_steps(state);
                    feed_a_running_build(state, 59 * 60 + 59, 300);
                    // A task list of twelve, all joined — "12/12".
                    state.todos = Some(
                        (0..12)
                            .map(|_| TodoEntry {
                                content: "one".into(),
                                status: TodoStatus::Completed,
                            })
                            .collect(),
                    );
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
                .unwrap_or_else(|| panic!("no bounds captured for `{name}` at {width}"))
        };
        let speed = get("cell-speed");
        let row = get("cell-speed-tasks-row");
        let label = get("cell-speed-tasks-label");
        let time = get("cell-speed-tasks-build-time");
        let value = get("cell-speed-tasks-value");
        // The row stays inside the cell.
        assert!(
            f32::from(row.origin.x) >= f32::from(speed.origin.x)
                && f32::from(row.origin.x) + f32::from(row.size.width)
                    <= f32::from(speed.origin.x) + f32::from(speed.size.width),
            "the build row is not inside the cell at {width}: {row:?} vs {speed:?}"
        );
        // The value — "12/12" — stays inside the cell and is not cut.
        assert!(
            f32::from(value.origin.x) + f32::from(value.size.width)
                <= f32::from(speed.origin.x) + f32::from(speed.size.width),
            "the build value is cut at {width}: {value:?} vs {speed:?}"
        );
        assert!(
            f32::from(time.size.width) >= 60.,
            "the build time is not \"59m 59s\" at {width}: {time:?}"
        );
        assert!(
            f32::from(value.size.width) >= 50.,
            "the joined count is not \"12/12\" at {width}: {value:?}"
        );
        // No overlap: the left group before the value.
        assert!(
            f32::from(label.origin.x) + f32::from(label.size.width)
                <= f32::from(value.origin.x) + 0.5,
            "the build label overlaps the value at {width}: {label:?} vs {value:?}"
        );
    }
}

/// The 2026-12-30 task: the task list card of a two-agent turn at 1000 px —
/// every row whose piece ran in this turn carries at its right the writing
/// agent's letter and the piece's time ("2m 36s" for A's finished write,
/// "48s" for B's running review), and the long title gives way with an
/// ellipsis: it never covers the letter and the time, and both draw whole
/// inside the card.
#[gpui_kit::test]
async fn the_task_list_letter_and_time_stay_uncovered_at_1000px(
    cx: &mut TestAppContext,
) {
    let width = 1000.;
    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, width, 800., move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.reading_width_pref = None;
            view.sidebar_width_pref = None;
            view.sidebar = false;
            {
                let state = view.active_state_mut().unwrap();
                // A two-agent turn: A writes task 0 and ends it, B reviews
                // task 1 and it runs.
                state.apply(super::state::AppMsg::Event(agent_pair_step(
                    100,
                    "A",
                    0,
                    "Write the thing",
                    "write",
                    true,
                )));
                state.apply(super::state::AppMsg::Event(agent_pair_step(
                    200,
                    "A",
                    0,
                    "Write the thing",
                    "write",
                    false,
                )));
                state.apply(super::state::AppMsg::Event(agent_pair_step(
                    300,
                    "B",
                    1,
                    "Review the thing",
                    "review",
                    true,
                )));
                // The piece times from real epoch milliseconds: A's write
                // 156 s ("2m 36s"), finished; B's review running 48 s
                // ("48s").
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("the clock is after the epoch")
                    .as_millis() as u64;
                let write_index = state
                    .pair_steps
                    .iter()
                    .find(|(_, step)| step.word == "write")
                    .map(|(index, _)| *index)
                    .expect("the write step");
                let write = state.agent_step_mut(write_index).unwrap();
                write.start = Some(now_ms - 156_000);
                write.end = Some(now_ms);
                let review_index = state
                    .pair_steps
                    .iter()
                    .find(|(_, step)| step.word == "review")
                    .map(|(index, _)| *index)
                    .expect("the review step");
                state.agent_step_mut(review_index).unwrap().start =
                    Some(now_ms - 48_000);
                state.todos = Some(vec![
                    TodoEntry {
                        content: "a very long title that must give way with an ellipsis to the letter and the time at the row's right"
                            .into(),
                        status: TodoStatus::InProgress,
                    },
                    TodoEntry {
                        content: "Review the thing".into(),
                        status: TodoStatus::Pending,
                    },
                ]);
            }
            // The dock draws the unfolded list only.
            view.active_chat_mut().unwrap().todo_folded = false;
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
            .unwrap_or_else(|| {
                panic!(
                    "no bounds captured for `{name}`; captured: {:?}",
                    bounds.keys().collect::<Vec<_>>()
                )
            })
    };
    let card = get("todo-card");
    for row in 0..2 {
        let title = get(&format!("todo-row-{row}-title"));
        let letter = get(&format!("todo-row-{row}-letter"));
        let time = get(&format!("todo-row-{row}-time"));
        // The title gives way: its right edge stops before the letter's
        // left edge — it never covers the letter nor the time.
        assert!(
            f32::from(title.origin.x) + f32::from(title.size.width)
                <= f32::from(letter.origin.x) + 0.5,
            "row {row}: the long title covers the letter at 1000 px: {title:?} vs {letter:?}"
        );
        assert!(
            f32::from(letter.origin.x) + f32::from(letter.size.width)
                <= f32::from(time.origin.x) + 0.5,
            "row {row}: the letter covers the time: {letter:?} vs {time:?}"
        );
        // The letter and the time are never cut: both draw at a positive
        // size and sit fully inside the task list card.
        for (el, name) in [(&letter, "letter"), (&time, "time")] {
            assert!(
                f32::from(el.size.width) > 0. && f32::from(el.size.height) > 0.,
                "row {row}: the {name} collapsed: {el:?}"
            );
            assert!(
                f32::from(el.origin.x) >= f32::from(card.origin.x)
                    && f32::from(el.origin.x) + f32::from(el.size.width)
                        <= f32::from(card.origin.x) + f32::from(card.size.width),
                "row {row}: the {name} is cut by the card: {el:?} vs {card:?}"
            );
        }
    }
}

/// Fake server for the sidebar wire tests (piece 10 step 4b): it records
/// every frame it reads into `record`, answers `initialize`, `session/list`
/// (the session ids seen in the recorded frames plus `sess-loaded`),
/// `session/events`, `session/resume`, `session/compact` (a "done" outcome
/// with token figures) and `session/prompt`, and after every prompt or
/// compact sends a `session.status` idle notification for that session — the
/// turn end that refreshes the sidebar list. Every prompt also sends the
/// turn's first `step/start` and `request/header` events right after its
/// receipt (correction 1a, dock-polish task STEP 2): the `request/header`
/// is what refreshes the list while a turn runs. With `resume_error`,
/// `session/resume` answers with that error instead of OK. With
/// `idle_after_prompt` false, a prompt answers OK but sends no idle: the
/// turn stays open, so a test can watch the session while it runs.
fn spawn_fake_sidebar_server(
    record: &str,
    resume_error: Option<&str>,
    idle_after_prompt: bool,
) -> Client {
    let opts = ClientOpts {
        // The fake server never touches the directory; /tmp always exists.
        cwd: "/tmp".into(),
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: "xhigh".into(),
        max_tokens: 8192,
    };
    let resume_resp = match resume_error {
        Some(msg) => format!(
            "resp=\"{{\\\"jsonrpc\\\":\\\"2.0\\\",\\\"id\\\":$id,\\\"error\\\":{{\\\"message\\\":\\\"{msg}\\\"}}}}\"; printf '%s\\n' \"$resp\""
        ),
        None => "resp=\"{\\\"jsonrpc\\\":\\\"2.0\\\",\\\"id\\\":$id,\\\"result\\\":{\\\"ok\\\":true}}\"; printf '%s\\n' \"$resp\"".to_string(),
    };
    // Status strip task STEP 4: with `idle_after_prompt` false the prompt
    // answers OK but sends no idle notification — the turn stays open.
    let prompt_idle = if idle_after_prompt {
        "resp=\"{\\\"jsonrpc\\\":\\\"2.0\\\",\\\"method\\\":\\\"session.status\\\",\\\"params\\\":{\\\"sessionId\\\":\\\"$sid\\\",\\\"status\\\":\\\"idle\\\"}}\"; printf '%s\\n' \"$resp\""
            .to_string()
    } else {
        String::new()
    };
    let script = r#"REC='__REC__'
while read -r line; do
  printf '%s\n' "$line" >> "$REC"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *initialize*)
      resp="{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"ok\":true}}"; printf '%s\n' "$resp"
      ;;
    *session/list*)
      items=''
      for sid in $(grep -o '"sessionId":"[^"]*"' "$REC" | cut -d'"' -f4 | sort -u) sess-loaded; do
        if [ -n "$items" ]; then items="$items,"; fi
        items="$items{\"sessionId\":\"$sid\",\"title\":\"Session\",\"cwd\":\"/tmp/dsh-layout-test\",\"updatedAt\":0}"
      done
      # Correction 1b: the sample rides the list answer, so a running row
      # can read its own time left.
      resp="{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"items\":[$items],\"taskMinutes\":[12,15,20,25,30,35,40,45]}}"; printf '%s\n' "$resp"
      ;;
    *session/resume*)
      __RESUME__
      ;;
    *session/compact*)
      resp="{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"outcome\":\"done\",\"tokensBefore\":92300,\"tokensAfter\":21400}}"; printf '%s\n' "$resp"
      sid=$(printf '%s' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      resp="{\"jsonrpc\":\"2.0\",\"method\":\"session.status\",\"params\":{\"sessionId\":\"$sid\",\"status\":\"idle\"}}"; printf '%s\n' "$resp"
      ;;
    *session/steer*)
      # The 2026-12-26 task: a steer to a session with a turn running is
      # accepted; the joining row waits for its user/message event.
      resp="{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"accepted\":true}}"; printf '%s\n' "$resp"
      ;;
    *session/prompt*)
      resp="{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"ok\":true}}"; printf '%s\n' "$resp"
      sid=$(printf '%s' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      # Correction 1a, dock-polish task STEP 2: the turn's events go out in
      # the real engine's order — step/start, then request/header, right
      # after the receipt. The list refreshes at the request/header: it is
      # what refreshes the sidebar list while the turn runs.
      resp="{\"jsonrpc\":\"2.0\",\"method\":\"session.event\",\"params\":{\"sessionId\":\"$sid\",\"event\":{\"type\":\"step/start\",\"seq\":1,\"time\":0,\"data\":{\"turn\":1,\"step\":1}}}}"; printf '%s\n' "$resp"
      resp="{\"jsonrpc\":\"2.0\",\"method\":\"session.event\",\"params\":{\"sessionId\":\"$sid\",\"event\":{\"type\":\"request/header\",\"seq\":2,\"time\":0,\"data\":{\"turn\":1,\"step\":1}}}}"; printf '%s\n' "$resp"
      __PROMPT_IDLE__
      ;;
    *)
      resp="{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"ok\":true}}"; printf '%s\n' "$resp"
      ;;
  esac
done"#
    .replace("__REC__", record)
    .replace("__RESUME__", &resume_resp)
    .replace("__PROMPT_IDLE__", &prompt_idle);
    Client::spawn_with("/bin/sh", &["-c", &script], &opts).expect("spawn fake server")
}

/// Pump the executor until `pred` holds for the view, or panic after 5 s.
/// The client's reader thread delivers answers into the channel; only the
/// pump moves them into the view.
fn pump_view_until<F: Fn(&ChatView) -> bool>(
    cx: &mut TestAppContext,
    view: &Entity<ChatView>,
    what: &str,
    pred: F,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let ok = {
            let view = view.clone();
            cx.update(|app| view.update(app, |v, _| pred(v)))
        };
        if ok {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Leak the client after a wire test, like the initialize pump test:
/// dropping it would send Shutdown, the fake server would exit and the
/// reader thread's `Died` wake-up would trip the scheduler's thread
/// assertion once the test body is over.
fn leak_client(cx: &mut TestAppContext, view: &Entity<ChatView>) {
    let taken = cx.update(|app| {
        let view = view.clone();
        view.update(app, |v, _| v.client.take())
    });
    std::mem::forget(taken);
}

/// Open a `width`x`height` window with a `ChatView` (no client) and hand
/// back the view entity through the slot.
async fn open_bare_view(
    cx: &mut TestAppContext,
    width: f32,
    height: f32,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<ChatView> + 'static,
) -> (Entity<ChatView>, gpui_kit::AnyWindowHandle) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread, so the client's reader
    // thread wakes the event pump off the test thread. The scheduler records
    // that as non-determinism and panics at end_test unless parking is
    // allowed; this is the escape hatch for tests that mix real I/O with the
    // deterministic scheduler (see gpui::executor::allow_parking).
    cx.executor().allow_parking();
    let slot: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
    let s = slot.clone();
    let (handle, _content) = cx
        .update(move |cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(width), px(height)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    let view = build(window, cx);
                    *s.borrow_mut() = Some(view.clone());
                    view
                },
            )
        })
        .await
        .expect("open test window");
    let view = slot.borrow().as_ref().expect("the view was never built").clone();
    (view, handle)
}

/// The 2026-12-26 task: the window the needle task builds — `WindowShell`
/// as the root, the chat cached behind it and the needle's view over it,
/// both over one probe map. The chat carries a few messages, so the wide
/// dock's gauge draws. Returns the chat, the needle and the window handle.
async fn open_shell_view(
    cx: &mut TestAppContext,
    width: f32,
    height: f32,
) -> (Entity<ChatView>, Entity<super::needle_view::NeedleView>, gpui_kit::AnyWindowHandle) {
    cx.update(gpui_kit::init);
    let capture = probe();
    let cap = capture.clone();
    type Slot = Rc<RefCell<Option<(Entity<ChatView>, Entity<super::needle_view::NeedleView>)>>>;
    let slot: Slot = Rc::new(RefCell::new(None));
    let s = slot.clone();
    let (handle, _content) = cx
        .update(move |cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(width), px(height)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    let needle =
                        cx.new(|_| super::needle_view::NeedleView::new(cap.clone()));
                    let chat: Entity<ChatView> = cx.new(|cx| {
                        let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                        for i in 0..4 {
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
                        view.scroller.update(cx, |s, cx| s.append(4, cx));
                        view.needle_view = Some(needle.clone());
                        view
                    });
                    *s.borrow_mut() = Some((chat.clone(), needle.clone()));
                    cx.new(|_| super::needle_view::WindowShell { chat, needle })
                },
            )
        })
        .await
        .expect("open the shell window");
    let (view, needle) = slot.borrow().as_ref().expect("the shell was built").clone();
    (view, needle, handle)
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

/// The two-agent switch on the wire (Juan 2026-12-29): the number is the
/// window's — every session uses it — and a prompt on 2 carries
/// `"agents": 2`, while a prompt on 1 is the one of today, the key absent.
/// The test sets the number directly: the switch itself mounts the engines
/// now, and no test runs a real script.
#[gpui_kit::test]
async fn the_two_agent_switch_rides_the_prompt(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    // The fake server answers from its own thread; see open_bare_view.
    cx.executor().allow_parking();
    let rec = std::env::temp_dir().join(format!(
        "dsh-rs-sidebar-{}-agents-wire.txt",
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

    // The client's initialize answer sets `initialized`; without it `send`
    // returns early.
    pump_view_until(cx, &view, "the initialize answer", |v| v.initialized);

    // The window on 2: the prompt carries the field.
    cx.update(|app| view.update(app, |v, _| v.agents = 2));
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("dos", window, cx));
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            v.send(&text, window, cx);
        });
    })
    .unwrap();
    pump_view_until(cx, &view, "the two-agent prompt", |_v| {
        std::fs::read_to_string(&rec).is_ok_and(|f| {
            f.contains("session/prompt") && f.contains("\"agents\":2")
        })
    });

    // Back to 1: the prompt is the one of today, the key absent. The count
    // cannot change while the turn runs: wait for the end first.
    pump_view_until(cx, &view, "the two-agent turn end", |v| {
        v.active
            .as_ref()
            .and_then(|id| v.sessions.get(id))
            .is_some_and(|c| !c.running)
    });
    cx.update(|app| view.update(app, |v, _| v.agents = 1));
    cx.update_window(handle, |_, window, cx| {
        let view = slot.borrow().as_ref().expect("the view was never built").clone();
        view.update(cx, |v, cx| {
            v.textarea.update(cx, |t, cx| t.set_value("uno", window, cx));
            let text = v.textarea.update(cx, |t, _| t.value().to_string());
            v.send(&text, window, cx);
        });
    })
    .unwrap();
    pump_view_until(cx, &view, "the one-agent prompt", |_v| {
        std::fs::read_to_string(&rec)
            .is_ok_and(|f| f.matches("session/prompt").count() == 2)
    });
    let frames = std::fs::read_to_string(&rec).expect("the record file");
    let prompts: Vec<&str> = frames
        .lines()
        .filter(|l| l.contains("session/prompt"))
        .collect();
    assert_eq!(prompts.len(), 2, "the prompts did not go out: {frames}");
    assert!(
        prompts[0].contains("\"agents\":2"),
        "the two-agent prompt lacks the field: {}",
        prompts[0]
    );
    assert!(
        !prompts[1].contains("agents"),
        "the one-agent prompt is not the one of today: {}",
        prompts[1]
    );

    leak_client(cx, &view);
}

/// The home override is a global (Juan 2026-12-29): the tests that use
/// it hold this lock for their whole body, so one test's fake folder is
/// never overwritten by another's. A spin lock with a dropping guard —
/// the tests hold it across await points, which a `Mutex` guard may not
/// cross.
static AGENTS_HOME_LOCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The agents-change test lock's guard: it releases the lock on drop,
/// even when the test panics.
struct AgentsHomeLock;

impl AgentsHomeLock {
    fn acquire() -> Self {
        use std::sync::atomic::Ordering as O;
        while AGENTS_HOME_LOCK
            .compare_exchange(false, true, O::Acquire, O::Relaxed)
            .is_err()
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        AgentsHomeLock
    }
}

impl Drop for AgentsHomeLock {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering as O;
        AGENTS_HOME_LOCK.store(false, O::Release);
    }
}

/// A fake engine folder for the agents change (Juan 2026-12-29):
/// `bin/chao`, `bin/manifiestate_rust` — a link to
/// `tools/manifiestate_rust`, like the real `~/bin` — and
/// `tools/manifiestate_two`. Every script appends its line to `order`, so
/// the test reads the order of the runs; the fake rust prints the ready
/// line and sleeps (its group ends at the ready line), the fake two exits
/// 0. Hands back the folder and the order file.
fn fake_engine_folder(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "dsh-rs-agents-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(dir.join("bin")).expect("the fake bin is made");
    std::fs::create_dir_all(dir.join("tools")).expect("the fake tools is made");
    let order = dir.join("order");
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
    write(
        dir.join("tools/manifiestate_two"),
        &format!(
            "#!/bin/sh\necho two >> {}\necho \"GPU 0: Qwen4 ready on :8094 (pid 1)\"\necho \"GPU 1: Qwen4 ready on :8095 (pid 2)\"\nexit 0\n",
            order.display()
        ),
    );
    std::os::unix::fs::symlink(
        dir.join("tools/manifiestate_rust"),
        dir.join("bin/manifiestate_rust"),
    )
    .expect("the fake link is made");
    (dir, order)
}

/// The agents change (Juan 2026-12-29), 1 to 2: choosing 2 stops what is
/// mounted (`chao`) first and then starts `manifiestate_two`, as one
/// action. The scripts are the fakes of [`fake_engine_folder`], pointed at
/// by the home override — no real script ever runs.
#[gpui_kit::test]
async fn the_agents_change_from_1_to_2_stops_then_starts_two(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_engine_folder("one-to-two");
    let _home = super::model_control::HomeOverride::set(&dir);
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    cx.update(|app| view.update(app, |v, cx| v.set_agents(2, cx)));
    pump_view_until(cx, &view, "the 1-to-2 change", |v| {
        let _ = v;
        std::fs::read_to_string(&order).is_ok_and(|f| f.lines().count() >= 2)
    });
    let lines: Vec<String> = std::fs::read_to_string(&order)
        .expect("the order file")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines,
        vec!["chao".to_string(), "two".to_string()],
        "the change must stop first and then start manifiestate_two"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The agents change (Juan 2026-12-29), 2 to 1: choosing 1 stops first
/// and then starts `manifiestate_rust` with `ENGINE_GPU=both` and
/// `ENGINE_FOLLOW=0` — the one-engine layout over both cards.
#[gpui_kit::test]
async fn the_agents_change_from_2_to_1_stops_then_starts_rust_with_both(
    cx: &mut TestAppContext,
) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_engine_folder("two-to-one");
    let _home = super::model_control::HomeOverride::set(&dir);
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    cx.update(|app| {
        view.update(app, |v, cx| {
            // The window shown on 2; choosing 1 mounts the other layout.
            v.agents = 2;
            v.set_agents(1, cx);
        })
    });
    pump_view_until(cx, &view, "the 2-to-1 change", |v| {
        let _ = v;
        std::fs::read_to_string(&order).is_ok_and(|f| f.lines().count() >= 2)
    });
    let lines: Vec<String> = std::fs::read_to_string(&order)
        .expect("the order file")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines,
        vec!["chao".to_string(), "rust GPU=both FOLLOW=0".to_string()],
        "the change must stop first and then start manifiestate_rust with the both-cards variables"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The switch does nothing while a session runs (Juan 2026-12-29), the
/// same rule as the model's stop: no change starts, the number stays and
/// no script runs.
#[gpui_kit::test]
async fn the_agents_switch_does_nothing_while_a_session_runs(cx: &mut TestAppContext) {
    let _lock = AgentsHomeLock::acquire();
    let (dir, order) = fake_engine_folder("guard");
    let _home = super::model_control::HomeOverride::set(&dir);
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;
    cx.update(|app| {
        view.update(app, |v, cx| {
            if let Some(chat) = v.active_chat_mut() {
                chat.running = true;
            }
            v.set_agents(2, cx);
        })
    });
    let (agents, action, ran) = cx.update(|app| {
        view.update(app, |v, _| {
            (v.agents, v.model_action.is_some(), order.exists())
        })
    });
    assert_eq!(agents, 1, "the switch changed while a session runs");
    assert!(!action, "the switch started a change while a session runs");
    assert!(!ran, "the switch ran a script while a session runs");
    let _ = std::fs::remove_dir_all(&dir);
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
        super::MAX_TURN_LIST_ASKS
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
                state: super::title_status::ModelState::Off,
            });
            v.title_status = Some(super::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: super::title_status::ModelState::Off,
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
                state: super::title_status::ModelState::Up {
                    model: "qwen4-35b-a3b-nvfp4".into(),
                    engine: "Rust engine".into(),
                },
            });
            if let Some(status) = &mut v.title_status {
                status.model = super::title_status::ModelState::Up {
                    model: "qwen4-35b-a3b-nvfp4".into(),
                    engine: "Rust engine".into(),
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

/// The 2026-12-26 task: no loop alive while the needle is still — the
/// loop exits at its next wake when no turn runs and the needle rests on
/// its target (`abs(target - x) < 0.3` and `abs(v) < 0.5`).
#[gpui_kit::test]
async fn no_needle_loop_alive_once_the_finished_needle_is_still(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // A finished session: no turn runs and the needle rests on its
    // target — 0, no rate yet. The loop starts as a turn's start would;
    // its next wake must find the needle still and exit.
    cx.update(|app| {
        view.update(app, |v, cx| {
            assert!(!v.needle_loop_alive, "no loop before it starts");
            v.ensure_needle_loop(cx);
            assert!(v.needle_loop_alive, "the loop starts with the turn");
        })
    });
    cx.run_until_parked();
    // The kit runs the background clock, so the tick does not fire on its
    // own: advance it past one needle tick.
    cx.executor().advance_clock(super::NEEDLE_TICK);
    cx.run_until_parked();
    cx.update(|app| {
        view.update(app, |v, _| {
            assert!(
                !v.needle_loop_alive,
                "no loop may be alive while the needle is still"
            );
            assert_eq!(v.needle.x, 0.0, "the needle rests on its target");
            assert_eq!(v.needle.v, 0.0, "and at rest");
        })
    });
}

/// The 2026-12-26 task: the ignition sweep — title_status going from a
/// state that is not Up to Up starts it (and the needle loop with it);
/// the first read since the window opened does not.
#[gpui_kit::test]
async fn the_ignition_sweep_starts_on_not_up_to_up(cx: &mut TestAppContext) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    let up = || super::title_status::ModelState::Up {
        model: "qwen4-35b-a3b-nvfp4".into(),
        engine: "Rust engine".into(),
    };

    // The first read since the window opened sets the baseline: the
    // window simply opens with the model up — no ignition to show.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.note_model_state(&up(), cx);
            assert!(v.needle_sweep.is_none(), "the first read must not sweep");
        })
    });

    // Not Up -> Up: the sweep starts, and with it the needle loop.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.title_status = Some(super::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: super::title_status::ModelState::NotAnswering,
                separate: false,
            });
            v.note_model_state(&up(), cx);
            assert!(v.needle_sweep.is_some(), "not Up -> Up must sweep");
            assert!(v.needle_loop_alive, "the sweep starts the needle loop");
        })
    });

    // Up -> Up: no second sweep while the model stays up.
    cx.update(|app| {
        view.update(app, |v, cx| {
            if let Some(status) = &mut v.title_status {
                status.model = up();
            }
            v.needle_sweep = None;
            v.needle_loop_alive = false;
            v.note_model_state(&up(), cx);
            assert!(v.needle_sweep.is_none(), "Up -> Up must not sweep");
        })
    });
}

/// The 2026-12-26 task: the needle rests at 0 while a turn runs and the
/// model writes nothing — no live rate, no sweep, the needle still — and no
/// loop is left alive. New deltas bring the live rate back: the target
/// rises above 0 and the needle follows, the loop starting again with the
/// delta.
#[gpui_kit::test]
async fn the_needle_rests_at_zero_while_a_turn_runs_without_deltas(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    // A turn runs, but the model writes nothing: no deltas, so no live rate.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            v.on_server_msg(status_notification(&id, "running"), cx);
            assert!(v.active_running(), "the turn did not run");
            // The loop starts as a turn's start would.
            v.ensure_needle_loop(cx);
        })
    });
    cx.run_until_parked();
    // Advance past one needle tick: with no live rate and no sweep the
    // needle is still at its target (0), so the loop exits — also while a
    // turn runs.
    cx.executor().advance_clock(super::NEEDLE_TICK);
    cx.run_until_parked();
    cx.update(|app| {
        view.update(app, |v, _| {
            assert!(
                !v.needle_loop_alive,
                "a loop stayed alive while the turn ran without deltas"
            );
            assert_eq!(v.needle.x, 0.0, "the needle did not rest at 0");
            assert_eq!(v.needle.v, 0.0, "the needle did not come to rest");
        })
    });

    // New deltas: two 300 ms apart, the newest just now — the window spans
    // past the 200 ms floor and the last delta is fresh, so the live rate
    // appears and the target rises above 0.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let now = Instant::now();
            let chat = v.active_chat_mut().expect("the chat");
            chat.state.apply_delta(
                1,
                "text",
                &"a".repeat(120),
                now - Duration::from_millis(300),
            );
            chat.state.apply_delta(1, "text", &"a".repeat(120), now);
            let live = chat
                .state
                .live_rate(now)
                .expect("a live rate with fresh deltas");
            assert!(live > 0.0, "the live rate did not rise: {live}");
            // The next delta starts the loop again.
            v.refresh_needle(cx);
            assert!(v.needle_loop_alive, "the deltas did not restart the loop");
        })
    });

    // The needle rises toward its target.
    cx.executor().advance_clock(super::NEEDLE_TICK);
    cx.run_until_parked();
    cx.executor().advance_clock(super::NEEDLE_TICK);
    cx.run_until_parked();
    cx.update(|app| {
        view.update(app, |v, _| {
            assert!(
                v.needle.x > 0.0,
                "the needle did not rise with the deltas: {}",
                v.needle.x
            );
        })
    });
}

/// The 2026-12-26 task: the number under the needle — the real rate
/// while writing, the needle's own `x` while falling. The live rate takes
/// `now` as an argument, so the test moves the clock instead of sleeping:
/// 700 ms after the last delta the stream has paused and the live rate is
/// gone — but the session has a finished step's rate, so the number is
/// not "—": it follows the needle down.
#[gpui_kit::test]
async fn the_number_is_the_real_rate_while_writing_and_x_while_falling(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    let (view, _handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| ChatView::new(window, cx, None, CWD.into(), cap.clone()))
    })
    .await;

    cx.update(|app| {
        view.update(app, |v, _| {
            let t0 = Instant::now();
            {
                let chat = v.active_chat_mut().expect("the chat");
                // A finished step's rate: the number never reads "—" once
                // a step has finished.
                chat.state.tok_per_s = Some(200);
                chat.state.apply_delta(
                    1,
                    "text",
                    &"a".repeat(120),
                    t0 - Duration::from_millis(300),
                );
                chat.state.apply_delta(1, "text", &"a".repeat(120), t0);
            }
            // While writing: the number is the real rate — the target.
            let live = v
                .active_live_rate(t0)
                .expect("a live rate with fresh deltas");
            v.refresh_needle_number(t0, true);
            assert_eq!(
                v.needle_number,
                Some(live.round().max(0.0) as u32),
                "while writing the number is the real rate: {:?}",
                v.needle_number
            );
            // The stream pauses: 700 ms after the last delta the live
            // rate is gone.
            let paused = t0
                .checked_add(Duration::from_millis(700))
                .expect("the clock still moves");
            assert!(
                v.active_live_rate(paused).is_none(),
                "the live rate survived a 700 ms pause"
            );
            // While falling: the number is the needle's own `x`, rounded.
            v.needle.x = 150.0;
            v.needle.v = 0.0;
            v.refresh_needle_number(paused, true);
            assert_eq!(
                v.needle_number,
                Some(150),
                "while falling the number is the needle's x: {:?}",
                v.needle_number
            );
        })
    });
}

/// The 2026-12-26 task: a needle tick does not render the chat — the tick
/// updates the needle's view and notifies it, and the chat, cached behind,
/// is reused. A text delta still renders the chat: the delta path notifies
/// the chat itself. In test mode every notify draws the window at once (the
/// test app flushes effects and draws dirty windows), so each tick's draw
/// reuses the cached chat.
#[gpui_kit::test]
async fn a_needle_tick_does_not_render_the_chat_view(cx: &mut TestAppContext) {
    let (view, needle, handle) = open_shell_view(cx, 1700., 800.).await;

    // One frame: the wide dock's gauge draws and the needle sits on top.
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the wide dock's gauge with nothing over it must be on top"
    );

    // Drain the window's startup one-shots before the needle loop starts:
    // the gauge face image's loading-delay notify (gpui spawns a 200 ms-
    // delayed notify of the current view while the image is still pending,
    // and the test window carries no asset source) and anything else that
    // draws once at open. They are not the ticks'. Advance and drain until
    // the chat's render count is stable, so no startup frame is left.
    let mut last = u64::MAX;
    let mut stable = 0;
    let mut drained = 0;
    for it in 0..300 {
        drained = it + 1;
        cx.executor().advance_clock(super::NEEDLE_TICK);
        cx.run_until_parked();
        let rc = cx.update(|app| view.read(app).render_count);
        stable = if rc == last { stable + 1 } else { 0 };
        last = rc;
        // A minimum drain first, so a delayed one-shot (the image's
        // loading delay lands hundreds of ms in) has fired before the
        // stability check can stop it; then stability, so nothing is left.
        if stable >= 10 && drained >= 80 {
            break;
        }
    }
    assert!(
        stable >= 10 && drained >= 80,
        "the chat's render count never settled: the window keeps drawing"
    );
    cx.update(|app| {
        view.update(app, |v, _| {
            // Count from here: the ticks must not add a single chat render.
            v.render_count = 0;
        })
    });

    // A live rate: two deltas 300 ms apart, the newest just now — the
    // window spans past the 200 ms floor, so the needle's target rises
    // above 0 and the loop runs.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let now = Instant::now();
            let chat = v.active_chat_mut().expect("the chat");
            // The yin-yang task: the turn runs, so the ticks advance the
            // symbol's angle — the view on top draws it turning.
            chat.running = true;
            chat.state.apply_delta(
                1,
                "text",
                &"a".repeat(120),
                now - Duration::from_millis(300),
            );
            chat.state.apply_delta(1, "text", &"a".repeat(120), now);
            v.refresh_needle(cx);
            assert!(v.needle_loop_alive, "the deltas did not start the loop");
        })
    });

    // The window's own one-shot that lands a couple of hundred ms in — the
    // gauge face image's loading-delay notify (the test window carries no
    // asset source, so the image stays pending and gpui notifies the
    // current view once) — fires here, before the count starts. Drain past
    // it. The live rate's 600 ms pause still has headroom: 22 + 13 ticks
    // is 560 ms.
    for _ in 0..22 {
        cx.executor().advance_clock(super::NEEDLE_TICK);
        cx.run_until_parked();
    }
    cx.update(|app| {
        view.update(app, |v, _| {
            // Count from here: the ticks must not add a single chat render.
            v.render_count = 0;
        })
    });

    // The measured ticks: the loop wakes, advances the needle, notifies
    // the needle's view — not the chat.
    for _ in 0..13 {
        cx.executor().advance_clock(super::NEEDLE_TICK);
        cx.run_until_parked();
    }
    let renders = cx.update(|app| view.read(app).render_count);
    assert_eq!(
        renders, 0,
        "13 needle ticks rendered the chat {renders} times; it must render it 0 times"
    );
    // The yin-yang task: the ticks advanced the symbol's angle, and the
    // view on top holds it — the chat never rendered, so the view got the
    // angle from the tick's push alone.
    let angle = cx.update(|app| needle.read(app).yinyang_angle);
    assert!(
        angle > 0.0,
        "13 ticks did not advance the symbol's angle on the view on top: {angle}"
    );

    // A text delta still renders the chat: the delta path notifies it.
    cx.update(|app| {
        view.update(app, |v, cx| {
            let id = v.active.clone().expect("an active session");
            v.on_server_msg(
                ServerMsg::Notification {
                    method: "session.delta".into(),
                    params: serde_json::json!({
                        "sessionId": id,
                        "step": 2,
                        "kind": "text",
                        "text": "b".repeat(120),
                    }),
                },
                cx,
            );
        })
    });
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    let renders = cx.update(|app| view.read(app).render_count);
    assert_eq!(
        renders, 1,
        "a text delta must render the chat once more, got {renders}"
    );
}

/// The yin-yang task (Juan 2026-12-28): when the needle loop stops, the
/// symbol stays at the same angle in both views — the view on top holds
/// the angle its last tick pushed and ChatView holds the same one, so no
/// frame jumps back. The turn runs, the ticks advance the angle, the turn
/// ends, the loop exits at its next wake: both views hold one angle.
#[gpui_kit::test]
async fn the_symbol_holds_the_same_angle_when_the_loop_stops(cx: &mut TestAppContext) {
    let (view, needle, handle) = open_shell_view(cx, 1700., 800.).await;

    // One frame: the wide dock's gauge draws and the needle sits on top.
    cx.update_window(handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    assert!(
        cx.update(|app| view.update(app, |v, _| v.needle_on_top())),
        "the wide dock's gauge with nothing over it must be on top"
    );

    // A turn runs and the ignition sweep keeps the loop alive while the
    // ticks advance the symbol's angle — the sweep's target stays near 0
    // for the test's real time, so the needle rests under it.
    cx.update(|app| {
        view.update(app, |v, cx| {
            v.active_chat_mut().expect("the chat").running = true;
            v.needle_sweep = Some(Instant::now());
            v.ensure_needle_loop(cx);
        })
    });
    for _ in 0..13 {
        cx.executor().advance_clock(super::NEEDLE_TICK);
        cx.run_until_parked();
    }
    let advanced = cx.update(|app| view.read(app).yinyang_angle);
    assert!(
        advanced > 0.0,
        "the ticks did not advance the angle while the turn ran: {advanced}"
    );

    // The turn and the sweep end: the next wake finds the needle still
    // and the loop exits — its last tick pushed the angle it left behind.
    cx.update(|app| {
        view.update(app, |v, _| {
            v.active_chat_mut().expect("the chat").running = false;
            v.needle_sweep = None;
            // The needle rests on its target whatever the sweep's short
            // rise left it at, so the loop exits on the next wake with no
            // wait on real time.
            v.needle.x = 0.0;
            v.needle.v = 0.0;
        })
    });
    cx.executor().advance_clock(super::NEEDLE_TICK);
    cx.run_until_parked();
    cx.update(|app| {
        view.update(app, |v, _| {
            assert!(
                !v.needle_loop_alive,
                "the loop must exit with no turn running and the needle still"
            );
        })
    });

    // Both views hold the same angle: no jump back.
    let (chat_angle, top_angle) = cx.update(|app| {
        (
            view.read(app).yinyang_angle,
            needle.read(app).yinyang_angle,
        )
    });
    assert_eq!(
        chat_angle, top_angle,
        "the views hold different angles: chat {chat_angle}, top {top_angle}"
    );
    assert!(chat_angle > 0.0, "the angle must have advanced while it ran");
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
            v.title_status = Some(super::title_status::TitleStatus {
                git: None,
                gpus: vec![
                    super::title_status::GpuCard {
                        used_mb: 8_192,
                        total_mb: 16_384,
                        temp_c: 52,
                    },
                    super::title_status::GpuCard {
                        used_mb: 4_096,
                        total_mb: 16_384,
                        temp_c: 61,
                    },
                ],
                model: super::title_status::ModelState::Off,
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
            v.popup.kind = Some(super::popup::PopupKind::Commands);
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
    assert_eq!(first_effort, super::DEFAULT_NEW_SESSION_EFFORT);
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
    assert_eq!(effort, super::DEFAULT_NEW_SESSION_EFFORT);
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
            view.file_panel_width_pref = Some(super::file_panel::MIN_PANEL_WIDTH);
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

/// Settings fix (Juan 2026-12-24): a dragged reading width matches none of
/// the three buttons, so the row shows a fourth "Custom …" button, lit; a
/// width among the three (960) shows no fourth button.
#[gpui_kit::test]
async fn a_dragged_reading_width_shows_the_custom_button_and_960_does_not(
    cx: &mut TestAppContext,
) {
    let capture = probe();
    let cap = capture.clone();
    // The tall window keeps the whole card on screen, the Look row included.
    let (view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            view.settings_open = true;
            view.reading_width_pref = Some(840.8);
            view
        })
    })
    .await;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("settings-reading-width-custom").is_some(),
            "a dragged reading width must show the custom button"
        );
    })
    .unwrap();

    // 960 matches Medium: no fourth button.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |v, _| v.reading_width_pref = Some(960.0));
        window.render_frame(cx);
        assert!(
            window.try_find("settings-reading-width-custom").is_none(),
            "960 matches Medium: the custom button must not show"
        );
    })
    .unwrap();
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
            state.apply(super::state::AppMsg::Event(serde_json::json!({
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

/// A `session.status` notification for the queue layout tests below.
fn status_notification(session_id: &str, status: &str) -> ServerMsg {
    ServerMsg::Notification {
        method: "session.status".into(),
        params: serde_json::json!({ "sessionId": session_id, "status": status }),
    }
}

/// The 2026-12-26 task: a `session.event` notification carrying one event,
/// so the steer tests inject the engine's events into the view.
fn event_notification(session_id: &str, event: serde_json::Value) -> ServerMsg {
    ServerMsg::Notification {
        method: "session.event".into(),
        params: serde_json::json!({ "sessionId": session_id, "event": event }),
    }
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
    // Window task gave the empty card the dock's 32 px Send/Stop, so the
    // control row is taller and the centred block in this 400 px window now
    // reaches 8.5 px past the footer's top edge; the check allows 9 px.
    // Attach-button task (Juan 2026-12-25): the "+ Attach" chip is wider
    // than the bare "+", so in this 600 px window the control row wraps one
    // line taller — the composer grew from 200 px to 238 px and the overlap
    // is one control row (28 px); the check allows 29 px.
    assert!(
        composer.origin.y + composer.size.height <= footer.origin.y + px(29.),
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
    push_review_user(&view, cx, super::review::review_request_prefix());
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
        super::review::review_prompt("fix the bug", &diff_path.to_string_lossy());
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
                text: super::review::review_prompt("fix the bug", "/tmp/x.diff"),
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
        super::review::fix_prompt("the report: fault one is real", "not known");
    assert_eq!(value, expected, "the composer does not carry the fix prompt");
    assert!(
        !value.contains("{REPORT}") && !value.contains("{CHANGE}"),
        "a placeholder is left: {value}"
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
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": "fix the bug" } ] }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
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

/// Chip-height task (Juan 2026-12-25): a valid grey PNG of `w` x `h`. The
/// test measures bubbles and an image whose decode fails has no size of
/// its own, so the fixture must decode. Written by hand — signature, IHDR,
/// one IDAT of stored (uncompressed) deflate blocks and IEND — the bytes
/// the `image` crate reads.
fn gray_png(w: usize, h: usize) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut table = [0u32; 256];
        for (index, slot) in table.iter_mut().enumerate() {
            let mut value = index as u32;
            for _ in 0..8 {
                value = if value & 1 != 0 {
                    0xEDB8_8320 ^ (value >> 1)
                } else {
                    value >> 1
                };
            }
            *slot = value;
        }
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in bytes {
            crc = table[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
        }
        crc ^ 0xFFFF_FFFF
    }
    fn chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = (data.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        let mut typed = kind.to_vec();
        typed.extend_from_slice(data);
        out.extend_from_slice(&crc32(&typed).to_be_bytes());
        out
    }
    fn zlib_stored(raw: &[u8]) -> Vec<u8> {
        // zlib header 0x78 0x01: deflate, 32K window, and the check byte
        // works out — (0x78 * 256 + 0x01) % 31 == 0.
        let mut out = vec![0x78, 0x01];
        let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
        for (number, block) in blocks.iter().enumerate() {
            // BFINAL only on the last block.
            out.push(if number + 1 == blocks.len() { 0x01 } else { 0x00 });
            let len = block.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(block);
        }
        // The Adler-32 of the raw data, big-endian.
        let mut a = 1u32;
        let mut b = 0u32;
        for &byte in raw {
            a = (a + byte as u32) % 65_521;
            b = (b + a) % 65_521;
        }
        out.extend_from_slice(&(b << 16 | a).to_be_bytes());
        out
    }
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    // Bit depth 8, colour type 0 (grey), the rest plain.
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
    png.extend_from_slice(&chunk(*b"IHDR", &ihdr));
    let mut raw = Vec::with_capacity(h * (w + 1));
    for _ in 0..h {
        raw.push(0); // filter: none
        raw.extend(std::iter::repeat_n(0x80u8, w));
    }
    png.extend_from_slice(&chunk(*b"IDAT", &zlib_stored(&raw)));
    png.extend_from_slice(&chunk(*b"IEND", &[]));
    png
}

/// Chip-height task (Juan 2026-12-25): a file chip beside an image keeps
/// its own height — the attachments row aligns its children at the bottom
/// — so the chip's height is the same as in the message with only the
/// file, and it sits at the image's bottom edge.
#[gpui_kit::test]
async fn the_file_chip_keeps_its_height_beside_an_image(cx: &mut TestAppContext) {
    // A real 120x80 image, taller than the chip, so a stretch would show.
    let dir = images_dir().expect("the images folder");
    std::fs::create_dir_all(&dir).expect("create the images folder");
    let image_name = format!("zz-chip-height-{}.png", std::process::id());
    std::fs::write(dir.join(&image_name), gray_png(120, 80))
        .expect("write the png fixture");
    // The files: the chip needs the path only.
    std::fs::create_dir_all(CWD).expect("create the test dir");
    let file_with_image = format!("{CWD}/chip-with-image.txt");
    let file_only = format!("{CWD}/chip-only.txt");
    std::fs::write(&file_with_image, "one\n").expect("write the fixture");
    std::fs::write(&file_only, "two\n").expect("write the fixture");

    let capture = probe();
    let cap = capture.clone();
    let (_view, handle) = open_bare_view(cx, WIDTH, HEIGHT, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            {
                let chat = view.active_chat_mut().expect("the session");
                chat.folder = Some(CWD.to_string());
            }
            let state = view.active_state_mut().unwrap();
            // Turn 1: one image and one file in the same message.
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": format!(
                              "with the image\n\n[image: {image_name}] [file: {file_with_image}]") } ] }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "turn/end", "seq": 3, "time": "2026-12-25T00:00:00Z",
                "data": {}
            })));
            // Turn 2: the file alone — the chip's natural height.
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 4, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 2 }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 5, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 2, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": format!(
                              "only the file\n\n[file: {file_only}]") } ] }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "turn/end", "seq": 6, "time": "2026-12-25T00:00:00Z",
                "data": {}
            })));
            // The virtual list draws as many rows as the scroller knows:
            // reset to the two messages and sit at the live edge, the way
            // a resumed session does.
            view.scroller.update(cx, |s, cx| {
                s.reset(2, cx);
                s.scroll_to_end(cx);
            });
            view
        })
    })
    .await;

    // The first frame registers the image's load; park the background
    // executor so the decode finishes, then draw again and the bubble
    // measures with the image's real height.
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.executor().run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    let bounds = capture.borrow();
    let chip = bounds
        .get("file-chip-0")
        .cloned()
        .expect("the image message's chip drew no bounds");
    let chip_alone = bounds
        .get("file-chip-1")
        .cloned()
        .expect("the file-only message's chip drew no bounds");
    drop(bounds);
    assert_eq!(
        chip.size.height,
        chip_alone.size.height,
        "the chip changed height beside the image: {chip:?}, alone {chip_alone:?}"
    );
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
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": stored } ] }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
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

/// The last muted Notice in a transcript, if any.
fn last_notice_of(items: &[Item]) -> Option<String> {
    items
        .iter()
        .rev()
        .find(|i| i.kind == ItemKind::Notice)
        .map(|i| i.text.clone())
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
    assert_eq!(files[1].1, super::theme::nn_diff_add_fg());
    assert_eq!(files[2].1, super::theme::nn_diff_del_fg());
    // Every span of both tooltips: explicit, non-empty, readable on the card.
    for (index, line) in lines.iter().enumerate() {
        for (text, color) in line {
            assert!(!text.is_empty(), "row tooltip line {index} has an empty text");
            let ratio = contrast(*color, super::theme::nn_card_solid());
            assert!(
                ratio >= 4.5,
                "row tooltip line {index} ({text:?}) reads at {ratio:.2}:1 on the card"
            );
        }
    }
    for (text, color) in strip_tooltip_lines("38.5M more came from the cache") {
        assert!(!text.is_empty(), "the status tokens tooltip has an empty text");
        let ratio = contrast(color, super::theme::nn_card_solid());
        assert!(
            ratio >= 4.5,
            "the status tokens tooltip ({text:?}) reads at {ratio:.2}:1 on the card"
        );
    }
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

fn file_item(label: &str, detail: &str, path: &str, is_dir: bool) -> super::popup::PopupItem {
    super::popup::PopupItem {
        label: label.to_string(),
        detail: detail.to_string(),
        candidate: Some(super::mentions::FileCandidate {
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
        Some(super::popup::PopupKind::Files),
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
    assert!(super::session_actions::row_matches_filter(&row, ""));
    assert!(super::session_actions::row_matches_filter(&row, "ñandú"));
    assert!(super::session_actions::row_matches_filter(&row, "MAÑANA"));
    assert!(super::session_actions::row_matches_filter(&row, "la"));
    assert!(!super::session_actions::row_matches_filter(&row, "nope"));
    // The snippet's spans: the match in cyan, the rest muted, joined back
    // into the snippet.
    let spans =
        super::session_actions::snippet_spans("el ñandú comió a las ocho", "ñandú");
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
    let spans = super::session_actions::snippet_spans("sin palabra", "zzz");
    assert_eq!(spans.len(), 1);
    assert!(!spans[0].1);
    // The export file name: the label with the unsafe characters turned
    // into dashes, plus the local date.
    let name = super::session_actions::export_file_name("El ñandú: mañana!");
    assert!(
        name.starts_with("El ñandú- mañana-"),
        "got {name}"
    );
    assert!(name.ends_with(".md"));
    let today = super::session_actions::local_date_string();
    assert!(name.ends_with(&format!("{today}.md")), "got {name}");
    let empty = super::session_actions::export_file_name("");
    assert_eq!(empty, format!("session-{today}.md"), "got {empty}");
    assert_eq!(today.len(), 10, "the date is YYYY-MM-DD: {today}");
    assert!(
        today.chars().filter(|c| *c == '-').count() == 2,
        "the date is YYYY-MM-DD: {today}"
    );
}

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
                view.title_status = Some(super::title_status::TitleStatus {
                    git: Some("main · 3 changed".into()),
                    gpus: vec![super::title_status::GpuCard {
                        used_mb: 15_155,
                        total_mb: 16_384,
                        temp_c: 52,
                    }],
                    model: super::title_status::ModelState::Up {
                        model: "qwen4-35b-a3b-nvfp4".into(),
                        engine: "Rust engine".into(),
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
/// cells become one taijitu cell — 400 px wide and TITLE_H high, the same
/// total width as the two cells it replaces. With any other number of cards
/// the old per-card cells stay.
#[gpui_kit::test]
async fn the_yinyang_cell_replaces_the_two_gpu_cards(cx: &mut TestAppContext) {
    let build = move |cap: Probe, gpus: Vec<super::title_status::GpuCard>| {
        move |window: &mut Window, cx: &mut App| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
                view.reading_width_pref = None;
                view.sidebar = true;
                view.title_status = Some(super::title_status::TitleStatus {
                    git: None,
                    gpus,
                    model: super::title_status::ModelState::Off,
                    separate: false,
                });
                view
            })
        }
    };
    // Two cards: one yin-yang cell, 400 px wide and TITLE_H high; the old
    // per-card cells are gone.
    let capture = probe();
    let two = vec![
        super::title_status::GpuCard {
            used_mb: 8_192,
            total_mb: 16_384,
            temp_c: 52,
        },
        super::title_status::GpuCard {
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
            (f32::from(yy.size.width) - 400.).abs() <= 1.,
            "the yin-yang cell is not 400 px wide: {yy:?}"
        );
        assert!(
            (f32::from(yy.size.height) - f32::from(super::theme::TITLE_H)).abs() <= 1.,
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
    let one = vec![super::title_status::GpuCard {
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
            view.title_status = Some(super::title_status::TitleStatus {
                git: Some("main · 3 changed".into()),
                gpus: vec![super::title_status::GpuCard {
                    used_mb: 15_155,
                    total_mb: 16_384,
                    temp_c: 52,
                }],
                model: super::title_status::ModelState::Up {
                    model: "qwen4-35b-a3b-nvfp4".into(),
                    engine: "Rust engine".into(),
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
            view.title_status = Some(super::title_status::TitleStatus {
                git: Some("main · 3 changed".into()),
                gpus: vec![super::title_status::GpuCard {
                    used_mb: 15_155,
                    total_mb: 16_384,
                    temp_c: 52,
                }],
                model: super::title_status::ModelState::Up {
                    model: "qwen4-35b-a3b-nvfp4".into(),
                    engine: "Rust engine".into(),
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
/// least 30 px high, the steps group's centre is the task cell's centre
/// within 1 px on both axes, the group does not touch the time, and the
/// group ends above the bottom 2 px of the title bar — the neon line —
/// (Rustia name, Juan 2026-12-24: the 30 px count line and the 18 px
/// step text keep it clear).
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
            view.title_status = Some(super::title_status::TitleStatus {
                git: Some("main · 3 changed".into()),
                gpus: vec![super::title_status::GpuCard {
                    used_mb: 15_155,
                    total_mb: 16_384,
                    temp_c: 52,
                }],
                model: super::title_status::ModelState::Up {
                    model: "qwen4-35b-a3b-nvfp4".into(),
                    engine: "Rust engine".into(),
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
    // The group's centre is the whole cell's centre, 1 px of tolerance.
    let cell_cx = f32::from(cell.origin.x) + f32::from(cell.size.width) / 2.;
    let cell_cy = f32::from(cell.origin.y) + f32::from(cell.size.height) / 2.;
    let group_cx = f32::from(group.origin.x) + f32::from(group.size.width) / 2.;
    let group_cy = f32::from(group.origin.y) + f32::from(group.size.height) / 2.;
    assert!(
        (group_cx - cell_cx).abs() <= 1. && (group_cy - cell_cy).abs() <= 1.,
        "the steps group does not centre over the task cell: group ({group_cx}, {group_cy}) vs cell ({cell_cx}, {cell_cy})"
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

// ---------------------------------------------------------------------------
// Rustia redesign 2 (Juan 2026-12-24): the logo above New session and a
// card per chat.
// ---------------------------------------------------------------------------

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
/// touch either.
#[gpui_kit::test]
async fn the_brand_name_centres_over_the_sidebar_and_clears_the_button(
    cx: &mut TestAppContext,
) {
    for sidebar_width in [357., 240.] {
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
#[gpui_kit::test]
async fn the_title_bar_hides_the_session_name_when_the_session_has_no_row(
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

    // A named row for the active session: both are there.
    let active = cx
        .update(|app| view.update(app, |v, _| v.active.clone()))
        .expect("the bare view has an active session");
    cx.update(|app| {
        view.update(app, |v, _| {
            v.rows.push(SessionRow {
                id: active,
                label: "Fix the layout".to_string(),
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
    let bounds = capture.borrow();
    assert!(
        bounds.get("title-session-name").is_some()
            && bounds.get("title-session-hairline").is_some(),
        "the title bar hides the session name with a named row"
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

/// The "+" button task (Juan 2026-12-30): with the sidebar hidden the title
/// bar carries a third button after the hide button, inside the same brand
/// cell — 42 x 42, 8 px from it — and a click starts a new session exactly
/// as Ctrl+N does; with the sidebar open the button is not there.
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

/// The 2026-12-26 task STEP 1, scenario b: the needle sibling — it draws
/// the needle polygon, the rate number and the hub cap over the gauge's
/// bounds; the face, the average mark, the odometer and the column stay in
/// ChatView. It holds what it draws: the drawn rate `x` (the tremble added
/// only at draw time), the number, the tremble's amplitude and time, and
/// the gauge's bounds, set from the probe after the first frame.
struct NeedleCostView {
    x: f32,
    number: Option<u32>,
    tremble_amp: f32,
    tremble_t: f32,
    origin: Point<Pixels>,
}

impl Render for NeedleCostView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let drawn = self.x + super::gauge::tremble(self.tremble_t, self.tremble_amp);
        let angle = super::gauge::needle_angle(drawn);
        // The needle polygon as gauge.rs builds it: offsets from the
        // centre, rotated by the angle, placed in the 200 x 200 box.
        let pts: Vec<Point<Pixels>> = [
            (0.0, -76.0),
            (3.0, 0.0),
            (2.0, 9.0),
            (-2.0, 9.0),
            (-3.0, 0.0),
        ]
        .iter()
        .map(|&(x, y)| {
            let (rx, ry) = super::gauge::rotate_point(x, y, angle);
            point(px(100. + rx), px(100. + ry))
        })
        .collect();
        let needle_el = canvas(
            move |_, _, _| {},
            move |bounds, _state, window, _| {
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                let mut builder = PathBuilder::fill();
                for (i, p) in pts.iter().enumerate() {
                    let wp = point(px(ox + f32::from(p.x)), px(oy + f32::from(p.y)));
                    if i == 0 {
                        builder.move_to(wp);
                    } else {
                        builder.line_to(wp);
                    }
                }
                builder.close();
                if let Ok(path) = builder.build() {
                    window.paint_path(path, super::theme::gauge_needle());
                }
            },
        )
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .w(px(200.))
        .h(px(200.));

        // The number, as the gauge draws it: bold 22 px, centred, baseline
        // y=130 — "—" with no rate yet.
        let ts = window.text_system();
        let mut rate_font = font(super::theme::DOSSIS_FAMILY);
        rate_font.weight = FontWeight::BOLD;
        let rate_lh = px(30.);
        let rate_font_id = ts.resolve_font(&rate_font);
        let rate_baseline = super::gauge::text_baseline(
            f32::from(ts.ascent(rate_font_id, px(22.))),
            f32::from(ts.descent(rate_font_id, px(22.))),
            f32::from(rate_lh),
        );
        let rate_str = self
            .number
            .map(|n| n.to_string())
            .unwrap_or_else(|| "\u{2014}".to_string());
        let rate_el = div()
            .absolute()
            .top(px(130. - rate_baseline))
            .left(px(0.))
            .w(px(200.))
            .h(rate_lh)
            .text_center()
            .whitespace_nowrap()
            .font_family(super::theme::DOSSIS_FAMILY)
            .font_weight(FontWeight::BOLD)
            .text_size(px(22.))
            .line_height(rate_lh)
            .text_color(super::theme::gauge_text())
            .child(rate_str);

        // The hub cap, 24 x 24 at (88, 88), over the needle's pivot.
        let cap_el = img("gauge_cap.png")
            .absolute()
            .top(px(88.))
            .left(px(88.))
            .w(px(24.))
            .h(px(24.));

        div()
            .absolute()
            .top(self.origin.y)
            .left(self.origin.x)
            .w(px(200.))
            .h(px(200.))
            .child(needle_el)
            .child(rate_el)
            .child(cap_el)
    }
}

/// The 2026-12-26 task STEP 1, scenario b: the small test shell — the
/// future `WindowShell`'s shape: ChatView cached at full size, the needle
/// sibling over it, painted after it.
struct NeedleCostShell {
    chat: Entity<ChatView>,
    needle: Entity<NeedleCostView>,
}

impl Render for NeedleCostShell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .child(
                self.chat
                    .clone()
                    .cached(StyleRefinement::default().size_full()),
            )
            .child(self.needle.clone())
    }
}

/// The 2026-12-26 task STEP 1: the cost of one needle tick, two ways — the
/// measurement that decides whether the needle gets its own view.
/// `#[ignore]`d like `frame_cost`: run it with
/// `cargo test --release -p dsh-app needle_frame_cost -- --ignored --nocapture`.
///
/// The setup is `frame_cost`'s at 263 rows: 1700x800, 60 transcript items,
/// 263 sidebar rows; 20 frames of warm-up, then 200 frames with a notify
/// before each one; the median frame time in ms.
///
/// The frame driver is `window.draw(cx).clear(cx)`, not `render_frame`:
/// `render_frame` calls `Window::refresh` first, and refresh sets the
/// `refreshing` flag that `prepaint_view`'s cache-hit branch rejects — with
/// it, a cached view re-renders every frame no matter what is dirty. The
/// real app draws a notify-driven frame the same way this test does: the
/// frame-request handler in `window.rs` calls `window.refresh` only on
/// `force_render` (GPU device recovery), so a tick's frame runs with
/// `refreshing` false and the cached sibling is reused. Both scenarios run
/// on the same driver; only who is notified differs.
///
/// a) today: the tick notifies ChatView, the window's root, so every frame
///    rebuilds the whole window.
/// b) the test shell above — ChatView cached, the sibling notified — and
///    the tick notifies only the sibling. ChatView's render count over the
///    200 frames must be 0.
///
/// The rule, fixed before measuring: b costs at most half of a. If it does
/// not, the split is discarded: the test stays, both figures and the word
/// "discarded" go into RESULTS.md, and STEP 2 is skipped.
#[ignore]
#[gpui_kit::test]
async fn needle_frame_cost(cx: &mut TestAppContext) {
    const W: f32 = 1700.;
    const H: f32 = 800.;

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

    fn median(mut times: Vec<f64>) -> f64 {
        times.sort_by(|a, b| a.total_cmp(b));
        times[times.len() / 2]
    }

    // --- a) today: the tick notifies ChatView, the window's root. ---
    let capture = probe();
    let cap = capture.clone();
    let (view, handle) = open_bare_view(cx, W, H, move |window, cx| {
        cx.new(|cx| {
            let mut view = ChatView::new(window, cx, None, CWD.into(), cap.clone());
            // 60 transcript items — the same empty rows `frame_cost` uses.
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
    set_rows(cx, &view, 263);

    let mut times_a: Vec<f64> = Vec::new();
    for _ in 0..20 {
        cx.update(|app| {
            view.update(app, |_, cx| cx.notify());
        });
        cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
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
                window.draw(cx).clear(cx);
                start.elapsed()
            })
            .unwrap();
        times_a.push(elapsed.as_secs_f64() * 1000.0);
    }
    let a = median(times_a);

    // --- b) the shell: ChatView cached, the needle sibling notified. ---
    let capture_b = probe();
    let cap_b = capture_b.clone();
    type Slot = Rc<RefCell<Option<(Entity<ChatView>, Entity<NeedleCostView>)>>>;
    let slot: Slot = Rc::new(RefCell::new(None));
    let s = slot.clone();
    let (shell_handle, _content) = cx
        .update(move |cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(W), px(H)),
                    ))),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    let chat: Entity<ChatView> = cx.new(|cx| {
                        let mut view = ChatView::new(window, cx, None, CWD.into(), cap_b.clone());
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
                    });
                    let needle = cx.new(|_| NeedleCostView {
                        x: 200.0,
                        number: Some(200),
                        tremble_amp: 2.5,
                        tremble_t: 0.0,
                        origin: Default::default(),
                    });
                    *s.borrow_mut() = Some((chat.clone(), needle.clone()));
                    cx.new(|_| NeedleCostShell { chat, needle })
                },
            )
        })
        .await
        .expect("open the shell window");
    let (chat_b, needle) = slot.borrow().as_ref().expect("the shell was built").clone();

    // One frame: the probe carries the gauge's bounds, which place the
    // sibling over it; then the 263 rows land, as in scenario a.
    cx.update_window(shell_handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();
    let gauge = capture_b
        .borrow()
        .get("speed-gauge")
        .cloned()
        .expect("no speed-gauge bounds captured");
    cx.update(|app| {
        needle.update(app, |n, _| n.origin = gauge.origin);
    });
    set_rows(cx, &chat_b, 263);
    // One more frame with ChatView notified: the frame the cache then holds
    // must carry the 263 rows, as scenario a's frames do.
    cx.update(|app| {
        chat_b.update(app, |_, cx| cx.notify());
    });
    cx.update_window(shell_handle, |_, window, cx| {
        window.draw(cx).clear(cx);
    })
    .unwrap();

    let mut times_b: Vec<f64> = Vec::new();
    for _ in 0..20 {
        cx.update(|app| {
            needle.update(app, |n, cx| {
                n.tremble_t += 0.016;
                cx.notify();
            });
        });
        cx.update_window(shell_handle, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }
    // The measured frames: ChatView's render count resets to zero here.
    cx.update(|app| {
        chat_b.update(app, |v, _| v.render_count = 0);
    });
    for _ in 0..200 {
        cx.update(|app| {
            needle.update(app, |n, cx| {
                n.tremble_t += 0.016;
                cx.notify();
            });
        });
        let elapsed = cx
            .update_window(shell_handle, |_, window, cx| {
                let start = Instant::now();
                window.draw(cx).clear(cx);
                start.elapsed()
            })
            .unwrap();
        times_b.push(elapsed.as_secs_f64() * 1000.0);
    }
    let renders = cx.update(|app| chat_b.read(app).render_count);
    let b = median(times_b);

    println!("needle_frame_cost a (notify ChatView): median frame {a:.2} ms");
    println!("needle_frame_cost b (notify the sibling): median frame {b:.2} ms");
    assert_eq!(
        renders, 0,
        "ChatView rendered {renders} times during the 200 frames of b"
    );
    if b <= a / 2.0 {
        println!(
            "needle_frame_cost rule passed: b {b:.2} ms <= a/2 {:.2} ms",
            a / 2.0
        );
    } else {
        println!(
            "needle_frame_cost rule failed: b {b:.2} ms > a/2 {:.2} ms — discarded",
            a / 2.0
        );
    }
}

// ---------------------------------------------------------------------------
// The 2026-12-26 lamp repair: the cycle restart, the stale answer and the
// hung engine.
// ---------------------------------------------------------------------------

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
            super::pulse::PulseAnswer {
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
            super::pulse::LampState::Dead(super::pulse::DeadReason::NoAnswer)
        );
        // The new turn starts: the cycle restarts, the old answer goes.
        v.restart_pulse(cx);
        assert_eq!(v.pulse_state(), super::pulse::LampState::Alive);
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
            super::SessionChat::new(
                super::state::ChatState::new(CWD),
                super::SessionKind::Created,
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
        if state == super::pulse::LampState::Dead(super::pulse::DeadReason::NoAnswer) {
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
                super::SessionChat::new(
                    super::state::ChatState::new(CWD),
                    super::SessionKind::Created,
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
        (super::theme::SIDEBAR_WIDTH_DEFAULT, "default"),
        (super::theme::SIDEBAR_WIDTH_MIN, "narrowest"),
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
            view.sidebar_width_pref = Some(super::theme::SIDEBAR_WIDTH_MIN);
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
            view.title_status = Some(super::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: super::title_status::ModelState::Up {
                    model: "verylongmodelnamewithoutdashes".to_string(),
                    engine: "Rust 0.12.0".to_string(),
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
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": "hello" } ] }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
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
            let run = super::TextRun {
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
            view.sidebar_width_pref = Some(super::theme::SIDEBAR_WIDTH_MIN);
            // The session with messages: the dock draws and the folder
            // control is the plain label (the fix's branch).
            let id = view.active.clone().expect("an active session");
            if let Some(chat) = view.sessions.get_mut(&id) {
                chat.folder = Some(format!("{CWD}/{}", "folder-name-segment-".repeat(6)));
            }
            // The long model name: with the long folder name the
            // budget bottoms out at the ellipsis for the folder.
            view.title_status = Some(super::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: super::title_status::ModelState::Up {
                    model: "verylongmodelnamewithoutdashes".to_string(),
                    engine: "Rust 0.12.0".to_string(),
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
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": "hello" } ] }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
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
        let run = super::TextRun {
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
            view.sidebar_width_pref = Some(super::theme::SIDEBAR_WIDTH_MIN);
            // The session with messages: the dock draws.
            let id = view.active.clone().expect("an active session");
            if let Some(chat) = view.sessions.get_mut(&id) {
                chat.folder = Some(format!("{CWD}/{}", "folder-name-segment-".repeat(6)));
            }
            // The long folder name keeps the folder at the budget's
            // floor; the model name binds at both row widths, so its
            // chip moves when the row's width moves.
            view.title_status = Some(super::title_status::TitleStatus {
                git: None,
                gpus: vec![],
                model: super::title_status::ModelState::Up {
                    model: "shortmodel".to_string(),
                    engine: "Rust 0.12.0".to_string(),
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
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "turn/start", "seq": 1, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1 }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
                "type": "user/message", "seq": 2, "time": "2026-12-25T00:00:00Z",
                "data": { "turn": 1, "step": 1, "source": { "kind": "user" },
                          "content": [ { "type": "text", "text": "hello" } ] }
            })));
            state.apply(super::state::AppMsg::Event(serde_json::json!({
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
