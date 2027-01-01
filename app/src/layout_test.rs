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

mod chat_test;

mod dock_test;

mod pair_test;

mod sessions_test;

mod sidebar_test;

mod settings_test;

mod title_bar_test;

mod composer_test;

mod review_test;

mod close_test;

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

/// The last muted Notice in a transcript, if any.
fn last_notice_of(items: &[Item]) -> Option<String> {
    items
        .iter()
        .rev()
        .find(|i| i.kind == ItemKind::Notice)
        .map(|i| i.text.clone())
}
