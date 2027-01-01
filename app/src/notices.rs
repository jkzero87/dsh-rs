//! The notice lines over the text box (Juan 2026-12-31): one thin line per
//! kind — the model change (title_status) and the waiting build — in the
//! app's own style, with an `x` to hide it. At most one line per kind; a
//! newer one replaces the older one of its kind. A hidden line comes back
//! only when its content changes. The line never covers the text box and
//! never takes the focus.

use super::*;
use gpui_kit::component::SemanticThemeTokens;

/// One notice line: its text and whether the `x` hid it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NoticeLine {
    pub text: String,
    pub hidden: bool,
}

/// Set one kind's line (2026-12-31): a newer text replaces the older one
/// of the kind and shows; the same text keeps the line as it is — a hidden
/// line stays hidden, so it comes back only when its content changes.
pub fn set(line: &mut Option<NoticeLine>, text: String) {
    match line {
        Some(current) if current.text == text => {}
        _ => *line = Some(NoticeLine { text, hidden: false }),
    }
}

/// Hide the line (the `x`): it draws nothing until its content changes.
pub fn hide(line: &mut Option<NoticeLine>) {
    if let Some(current) = line {
        current.hidden = true;
    }
}

impl ChatView {
    /// Hide one kind's notice line from the `x` click.
    pub(crate) fn hide_notice(&mut self, kind: &str, cx: &mut Context<Self>) {
        match kind {
            "model-notice" => hide(&mut self.model_notice),
            "build-notice" => hide(&mut self.build_notice),
            _ => {}
        }
        cx.notify();
    }

    /// The 2026-12-31 task: the notice lines above the text box — one thin
    /// muted line per kind that stands and is not hidden, an `x` at its
    /// right to hide it. `None` when no line draws. The layout tests read
    /// each line's text from `text_probe` under its kind's key, and the
    /// row's bounds from `bounds_probe`. `dock` tells the host: the line
    /// aligns with the composer's controls in both — the text at the left
    /// edge of the "+ Attach" text, the `x` at the right edge of Send —
    /// but the start card keeps 12 px at the right (the controls row's
    /// padding), while the dock's Send sits flush with the composer's
    /// right edge.
    pub(crate) fn notice_lines(
        &self,
        weak: &WeakEntity<ChatView>,
        tokens: &SemanticThemeTokens,
        text_probe: &Rc<RefCell<HashMap<String, String>>>,
        bounds_probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        dock: bool,
    ) -> Option<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(line) = self.model_notice.as_ref().filter(|line| !line.hidden) {
            rows.push(self.notice_row(
                "model-notice",
                line,
                weak,
                tokens,
                text_probe,
                bounds_probe,
                dock,
            ));
        }
        if let Some(line) = self.build_notice.as_ref().filter(|line| !line.hidden) {
            rows.push(self.notice_row(
                "build-notice",
                line,
                weak,
                tokens,
                text_probe,
                bounds_probe,
                dock,
            ));
        }
        if rows.is_empty() {
            return None;
        }
        Some(div().flex().flex_col().children(rows).into_any_element())
    }

    /// One notice line: the muted text at the left, the "Close Rustia"
    /// button when this is the build line, and the `x` at the right. The
    /// `x` is a plain div with a click — it hides the line and never takes
    /// the focus. The row keeps its side padding off the card's border and
    /// the text box's text: 22 px at the left — the controls row's 12 px
    /// plus the "+ Attach" chip's own 10 px, so the text starts at the
    /// same x as the chip's text — and at the right the host's padding
    /// (12 px in the start card, none in the dock, where Send is flush).
    /// The start card keeps 10 px over the line; the dock keeps its 6.
    /// The row's bounds go in `bounds_probe` as `notice-text-{kind}`,
    /// `close-rustia` and `notice-x-{kind}`, as the other controls do.
    fn notice_row(
        &self,
        kind: &'static str,
        line: &NoticeLine,
        weak: &WeakEntity<ChatView>,
        tokens: &SemanticThemeTokens,
        text_probe: &Rc<RefCell<HashMap<String, String>>>,
        bounds_probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        dock: bool,
    ) -> AnyElement {
        let text_probe = text_probe.clone();
        let probe_text = line.text.clone();
        let weak_x = weak.clone();
        let text = line.text.clone();
        let probe_text_div = bounds_probe.clone();
        let probe_key_text = format!("notice-text-{kind}");
        let mut row = div()
            .id(format!("notice-line-{kind}"))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .pl(px(22.))
            .pr(if dock { px(0.) } else { px(12.) })
            .pt(if dock { px(6.) } else { px(10.) })
            .pb(px(2.))
            .text_sm()
            .text_color(tokens.colors.muted_foreground)
            .on_prepaint(move |_, _, _| {
                text_probe
                    .borrow_mut()
                    .insert(kind.to_string(), probe_text.clone());
            })
            .child(
                div()
                    .id(format!("notice-text-{kind}"))
                    .flex_1()
                    // As the chips row: the text shrinks below its
                    // single-line width and wraps in a narrow window.
                    .min_w_0()
                    .on_prepaint(move |bounds, _, _| {
                        probe_text_div
                            .borrow_mut()
                            .insert(probe_key_text.clone(), bounds);
                    })
                    .child(text)
                    // Observed like the other controls: the layout tests
                    // read the text's bounds on it. Transparent in production.
                    .test_support(),
            );
        // The build line carries the "Close Rustia" button: it calls
        // `request_close`, the one close function, which closes at once or
        // raises the close card.
        if kind == "build-notice" {
            let weak_btn = weak.clone();
            let probe_btn = bounds_probe.clone();
            row = row.child(
                Button::new("close-rustia")
                    .label("Close Rustia")
                    .secondary()
                    .on_prepaint(move |bounds, _, _| {
                        probe_btn.borrow_mut().insert("close-rustia".into(), bounds);
                    })
                    .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        if let Some(view) = weak_btn.upgrade() {
                            view.update(cx, |view, cx| view.request_close(window, cx));
                        }
                    }),
            );
        }
        let probe_x = bounds_probe.clone();
        let probe_key_x = format!("notice-x-{kind}");
        row.child(
            div()
                .id(format!("notice-x-{kind}"))
                .cursor_pointer()
                .flex_shrink_0()
                // The `x` click area: at least 20 x 20 px, the glyph
                // centred in it.
                .flex()
                .items_center()
                .justify_center()
                .min_w(px(20.))
                .min_h(px(20.))
                .on_prepaint(move |bounds, _, _| {
                    probe_x
                        .borrow_mut()
                        .insert(probe_key_x.clone(), bounds);
                })
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak_x.upgrade() {
                        view.update(cx, |view, cx| view.hide_notice(kind, cx));
                    }
                })
                .child("x")
                // Observed like the other controls: the layout tests read
                // the `x`'s bounds on it. Transparent in production.
                .test_support(),
        )
        .into_any_element()
    }
}