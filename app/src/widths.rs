use super::*;

/// Which width a drag is moving (sidebar task step 3). The reading column is
/// centred, so its two handles move the width twice the pointer travel; the
/// sidebar's right-edge handle moves it one to one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WidthHandle {
    ReadingLeft,
    ReadingRight,
    Sidebar,
    /// File panel part 3: the file panel's left edge — one to one, and it
    /// grows when the pointer moves left.
    FilePanel,
}

impl WidthHandle {
    /// The smallest width this handle may reach, in px.
    pub(crate) fn min_width(self) -> f32 {
        match self {
            WidthHandle::Sidebar => theme::SIDEBAR_WIDTH_MIN,
            WidthHandle::FilePanel => file_panel::MIN_PANEL_WIDTH,
            WidthHandle::ReadingLeft | WidthHandle::ReadingRight => theme::READING_WIDTH_MIN,
        }
    }

    /// The default width a double click restores, in px.
    pub(crate) fn default_width(self) -> f32 {
        match self {
            WidthHandle::Sidebar => theme::SIDEBAR_WIDTH_DEFAULT,
            WidthHandle::ReadingLeft | WidthHandle::ReadingRight => {
                theme::READING_WIDTH_DEFAULT
            }
            // Not a fixed width: the file panel's default is its 45% share
            // of the room, so `restore_width_default` clears the preference
            // instead of saving a number.
            WidthHandle::FilePanel => 0.,
        }
    }

    /// Whether this handle moves the width by twice the pointer travel: the
    /// reading column is centred, so both edges move outward together.
    pub(crate) fn doubled_travel(self) -> bool {
        matches!(self, WidthHandle::ReadingLeft | WidthHandle::ReadingRight)
    }
}

/// The state of an in-flight width drag (sidebar task step 3). The limits are
/// computed when the drag starts, so a window resize mid-drag cannot break
/// the clamp; the saved preference is written when the drag ends.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WidthDrag {
    pub(crate) handle: WidthHandle,
    /// The width the drag started from, in px (already clamped for display).
    pub(crate) start_width: f32,
    /// The pointer x of the press that started the drag.
    pub(crate) origin_x: f32,
    /// The pointer x the width was last advanced to.
    pub(crate) applied_x: f32,
    /// The largest width the drag may reach, in px.
    pub(crate) max_width: f32,
    /// True once the pointer moved; a press without movement saves nothing.
    pub(crate) moved: bool,
}

/// The reading column's text width to draw (sidebar task step 3): the saved
/// preference clamped between the 640 px floor and `chat_width - 176` — dsh's
/// `resolveContentWidth`. Without a preference the default 760 shows. A chat
/// area too narrow for the floor shows the floor: the saved preference is
/// never overwritten by the clamp, only by a drag.
pub(crate) fn resolve_reading_width(chat_width: f32, preference: Option<f32>) -> f32 {
    let preference = preference.unwrap_or(theme::READING_WIDTH_DEFAULT);
    let max = theme::READING_WIDTH_MIN.max(chat_width - theme::READING_EDGE_BUDGET);
    preference.clamp(theme::READING_WIDTH_MIN, max)
}

/// The sidebar width to draw (sidebar task step 3): the saved preference
/// clamped to 240..=480 and to what the window allows — the chat area keeps
/// at least [`theme::CHAT_MIN_WIDTH`] (640 px of text plus the 48 px panel
/// gutter) when the window can afford it. A window too narrow for the
/// sidebar floor at any width shows the floor.
pub(crate) fn resolve_sidebar_width(window_width: f32, preference: Option<f32>) -> f32 {
    let preference = preference
        .unwrap_or(theme::SIDEBAR_WIDTH_DEFAULT)
        .clamp(theme::SIDEBAR_WIDTH_MIN, theme::SIDEBAR_WIDTH_MAX);
    let room = window_width - theme::CHAT_MIN_WIDTH;
    if room < theme::SIDEBAR_WIDTH_MIN {
        theme::SIDEBAR_WIDTH_MIN
    } else {
        preference.min(room).max(theme::SIDEBAR_WIDTH_MIN)
    }
}

/// Advance a width drag to pointer x `x` (sidebar task step 3): the pure
/// heart of the drag. Returns the new width and the pointer x the width was
/// advanced to. The centred reading column changes by twice the pointer
/// travel from the press, the sidebar one to one; the result stays inside
/// `[min_width, drag.max_width]`.
pub(crate) fn apply_width_drag(drag: &WidthDrag, x: f32, min_width: f32) -> (f32, f32) {
    let outward = match drag.handle {
        // The left handle grows the centred column by moving left; the file
        // panel's handle — on the panel's left edge — grows it the same way.
        WidthHandle::ReadingLeft | WidthHandle::FilePanel => drag.origin_x - x,
        WidthHandle::ReadingRight | WidthHandle::Sidebar => x - drag.origin_x,
    };
    let factor = if drag.handle.doubled_travel() {
        2.0
    } else {
        1.0
    };
    let width = (drag.start_width + factor * outward).clamp(min_width, drag.max_width);
    (width, x)
}

impl ChatView {

    // ── Draggable widths (sidebar task step 3) ───────────────────────────
    //
    // The reading column and the sidebar each carry one width the user drags
    // with a handle. The widths are pure numbers resolved from the saved
    // preference and the window size (`resolve_reading_width`,
    // `resolve_sidebar_width`); a drag advances the preference through
    // `apply_width_drag`. Nothing here stores a half-drawn layout: the view
    // holds the preference, the render resolves it, and a release writes it
    // to layout.json.

    /// The reading column's text width to draw now (sidebar task step 3):
    /// the preference resolved against the chat area width from the last
    /// frame's probe. Rows, the panel, the task line and the composer all
    /// read this one value. A missing probe (the first frame) means "roomy",
    /// so the preference or the default shows unclamped.
    pub(crate) fn current_reading_width(&self) -> f32 {
        let chat_width = self
            .bounds_probe
            .borrow()
            .get("chat-column")
            .map(|b| f32::from(b.size.width))
            .unwrap_or(f32::MAX);
        resolve_reading_width(chat_width, self.reading_width_pref)
    }

    /// The reading panel width to draw: the text width plus the 48 px gutter
    /// (sidebar task step 3).
    pub(crate) fn current_reading_panel_width(&self) -> f32 {
        self.current_reading_width() + theme::READING_PANEL_GUTTER
    }

    /// The sidebar width to draw now (sidebar task step 3): the preference
    /// resolved against the window width, so the chat area keeps its floor
    /// when the window allows it.
    pub(crate) fn current_sidebar_width(&self, window: &Window) -> f32 {
        resolve_sidebar_width(f32::from(window.bounds().size.width), self.sidebar_width_pref)
    }

    /// Begin a width drag on `handle` at pointer x `origin_x` (sidebar task
    /// step 3). The limits are computed here, from the widths drawn now, so
    /// a window resize mid-drag cannot break the clamp; `moved` stays false
    /// until the pointer actually travels, so a plain click saves nothing.
    pub(crate) fn begin_width_drag(
        &mut self,
        handle: WidthHandle,
        origin_x: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (start_width, max_width) = match handle {
            WidthHandle::ReadingLeft | WidthHandle::ReadingRight => {
                let chat_width = self
                    .bounds_probe
                    .borrow()
                    .get("chat-column")
                    .map(|b| f32::from(b.size.width))
                    .unwrap_or(f32::MAX);
                let max = theme::READING_WIDTH_MIN.max(chat_width - theme::READING_EDGE_BUDGET);
                (self.current_reading_width(), max)
            }
            WidthHandle::Sidebar => {
                let window_width = f32::from(window.bounds().size.width);
                let room = window_width - theme::CHAT_MIN_WIDTH;
                // The chat floor wins over the sidebar ceiling only when the
                // window cannot afford either; then the sidebar keeps its
                // minimum and the chat takes the rest.
                let max = if room < theme::SIDEBAR_WIDTH_MIN {
                    theme::SIDEBAR_WIDTH_MIN
                } else {
                    theme::SIDEBAR_WIDTH_MAX.min(room)
                };
                (self.current_sidebar_width(window), max)
            }
            WidthHandle::FilePanel => {
                // File panel part 3: the drag starts from the width drawn
                // now — the panel's room is the window width minus the
                // sidebar — and its maximum leaves the chat its floor.
                let window_width = f32::from(window.bounds().size.width);
                let room = window_width
                    - if self.sidebar {
                        self.current_sidebar_width(window)
                    } else {
                        0.
                    };
                (
                    file_panel::panel_width(room, self.file_panel_width_pref),
                    room - theme::CHAT_MIN_WIDTH,
                )
            }
        };
        self.width_drag = Some(WidthDrag {
            handle,
            start_width,
            origin_x,
            applied_x: origin_x,
            max_width: max_width.max(handle.min_width()),
            moved: false,
        });
        cx.notify();
    }

    /// Advance the drag in flight to pointer x `x` (sidebar task step 3).
    /// Called from the root's mouse move listener while the left button is
    /// pressed. The width the drag reaches becomes the preference right
    /// away — the render follows it every frame — and `moved` latches so the
    /// release knows whether to save.
    pub(crate) fn move_width_drag(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some(drag) = self.width_drag else {
            return;
        };
        let (width, applied_x) = apply_width_drag(&drag, x, drag.handle.min_width());
        let mut drag = drag;
        drag.applied_x = applied_x;
        drag.moved = true;
        self.width_drag = Some(drag);
        match drag.handle {
            WidthHandle::ReadingLeft | WidthHandle::ReadingRight => {
                self.reading_width_pref = Some(width)
            }
            WidthHandle::Sidebar => self.sidebar_width_pref = Some(width),
            WidthHandle::FilePanel => self.file_panel_width_pref = Some(width),
        }
        cx.notify();
    }

    /// End the drag in flight (sidebar task step 3): when the pointer moved,
    /// the width it reached is saved to layout.json. A press without
    /// movement — a plain click on a handle — saves nothing, as in dsh.
    pub(crate) fn end_width_drag(&mut self, cx: &mut Context<Self>) {
        let moved = self.width_drag.as_ref().is_some_and(|d| d.moved);
        self.width_drag = None;
        if moved {
            layout::save(&layout::Layout {
                reading_width: self.reading_width_pref,
                sidebar_width: self.sidebar_width_pref,
                file_panel_width: self.file_panel_width_pref,
            });
        }
        cx.notify();
    }

    /// Double click on a handle (sidebar task step 3): restore that width's
    /// default and save it, ending any drag in flight without saving it.
    /// File panel part 3: the file panel's default is no preference — its
    /// width is the 45% share of the room — so a double click clears the
    /// saved preference instead.
    pub(crate) fn restore_width_default(&mut self, handle: WidthHandle, cx: &mut Context<Self>) {
        self.width_drag = None;
        match handle {
            WidthHandle::ReadingLeft | WidthHandle::ReadingRight => {
                self.reading_width_pref = Some(handle.default_width())
            }
            WidthHandle::Sidebar => self.sidebar_width_pref = Some(handle.default_width()),
            WidthHandle::FilePanel => self.file_panel_width_pref = None,
        }
        layout::save(&layout::Layout {
            reading_width: self.reading_width_pref,
            sidebar_width: self.sidebar_width_pref,
            file_panel_width: self.file_panel_width_pref,
        });
        cx.notify();
    }

    /// The root's mouse move listener (sidebar task step 3): while a width
    /// drag is in flight and the left button is pressed, advance it to the
    /// pointer. The root is full window, so this sees the move wherever the
    /// pointer is — the drag does not depend on staying over the handle.
    pub(crate) fn on_root_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.width_drag.is_some() && event.pressed_button == Some(MouseButton::Left) {
            self.move_width_drag(f32::from(event.position.x), cx);
        }
    }

    /// The root's mouse up listener (sidebar task step 3): the drag ends
    /// here — the width it reached is saved when the pointer moved.
    pub(crate) fn on_root_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.width_drag.is_some() {
            self.end_width_drag(cx);
        }
    }

    /// The root's mouse down listener (sidebar task step 3): a press
    /// anywhere ends a drag left in flight — released outside the window,
    /// say — saving it when the pointer moved. The handles stop propagation
    /// on their own presses, so this never ends the drag a handle just
    /// started.
    pub(crate) fn on_root_mouse_down(
        &mut self,
        _event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.width_drag.is_some() {
            self.end_width_drag(cx);
        }
    }

    /// The drag handle element (sidebar task step 3): a ~10 px strip with
    /// the column-resize cursor on the edge it resizes, showing a thin cyan
    /// line on that edge while hovered or dragged. The reading column's left
    /// handle sits on the left and lights its right side; the right handle
    /// and the sidebar's sit on the right and light their left side; the
    /// file panel's (file panel part 3) sits on the panel's left edge and
    /// lights that same edge. A press starts the drag, a double click
    /// restores the default; the press stops propagation so the root's own
    /// mouse down listener does not end the drag it just started.
    pub(crate) fn width_handle(&self, handle: WidthHandle, weak: &WeakEntity<ChatView>) -> Div {
        let active = self.width_drag.is_some_and(|d| d.handle == handle)
            || self.width_hover == Some(handle);
        let strip_weak = weak.clone();
        let hover_weak = weak.clone();
        let line_on_right = handle == WidthHandle::ReadingLeft;
        // File panel part 3: the strip sits on the edge the handle resizes —
        // the reading column's left handle and the file panel's on their
        // left, the others on their right. The cyan line lights the edge:
        // the reading column's left handle on its inner (right) edge, every
        // other handle — the file panel's too — on its own edge.
        let strip_on_left = matches!(handle, WidthHandle::ReadingLeft | WidthHandle::FilePanel);
        let line: AnyElement = if active {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .w(px(2.))
                .bg(theme::nn_cyan())
                .when(line_on_right, |d| d.right_0())
                .when(!line_on_right, |d| d.left_0())
                .into_any_element()
        } else {
            // Inactive: an empty element, so the strip stays invisible
            // until the pointer hovers it or a drag lights it.
            div().into_any_element()
        };
        // The strip: a positioned, cursor-styled div. The hover listener is
        // the imperative one (plain Div has no fluent on_hover — only
        // Stateful wrappers do), the press listener the fluent one.
        let mut strip = div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(10.))
            .when(strip_on_left, |d| d.left_0())
            .when(!strip_on_left, |d| d.right_0())
            .cursor(CursorStyle::ResizeLeftRight);
        strip.interactivity().on_hover(move |hovered, _window, cx| {
            if let Some(view) = hover_weak.upgrade() {
                view.update(cx, |view, cx| {
                    view.width_hover = if *hovered {
                        Some(handle)
                    } else if view.width_hover == Some(handle) {
                        None
                    } else {
                        view.width_hover
                    };
                    cx.notify();
                });
            }
        });
        strip = strip.on_mouse_down(MouseButton::Left, move |event, window, cx| {
            if let Some(view) = strip_weak.upgrade() {
                view.update(cx, |view, cx| {
                    if event.click_count >= 2 {
                        view.restore_width_default(handle, cx);
                    } else {
                        view.begin_width_drag(
                            handle,
                            f32::from(event.position.x),
                            window,
                            cx,
                        );
                    }
                });
            }
            // The root's own mouse down listener ends a drag in flight;
            // it must not end the one this press just started.
            cx.stop_propagation();
        });
        strip.child(line)
    }

}
