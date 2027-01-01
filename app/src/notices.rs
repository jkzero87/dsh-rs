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
    /// each line's text from `text_probe` under its kind's key.
    pub(crate) fn notice_lines(
        &self,
        weak: &WeakEntity<ChatView>,
        tokens: &SemanticThemeTokens,
        text_probe: &Rc<RefCell<HashMap<String, String>>>,
    ) -> Option<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(line) = self.model_notice.as_ref().filter(|line| !line.hidden) {
            rows.push(self.notice_row("model-notice", line, weak, tokens, text_probe));
        }
        if let Some(line) = self.build_notice.as_ref().filter(|line| !line.hidden) {
            rows.push(self.notice_row("build-notice", line, weak, tokens, text_probe));
        }
        if rows.is_empty() {
            return None;
        }
        Some(div().flex().flex_col().children(rows).into_any_element())
    }

    /// One notice line: the muted text at the left and the `x` at the
    /// right. The `x` is a plain div with a click — it hides the line and
    /// never takes the focus.
    fn notice_row(
        &self,
        kind: &'static str,
        line: &NoticeLine,
        weak: &WeakEntity<ChatView>,
        tokens: &SemanticThemeTokens,
        text_probe: &Rc<RefCell<HashMap<String, String>>>,
    ) -> AnyElement {
        let text_probe = text_probe.clone();
        let probe_text = line.text.clone();
        let weak_x = weak.clone();
        let text = line.text.clone();
        div()
            .id(format!("notice-line-{kind}"))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .pt(px(6.))
            .pb(px(2.))
            .text_sm()
            .text_color(tokens.colors.muted_foreground)
            .on_prepaint(move |_, _, _| {
                text_probe
                    .borrow_mut()
                    .insert(kind.to_string(), probe_text.clone());
            })
            .child(div().flex_1().child(text))
            .child(
                div()
                    .id(format!("notice-x-{kind}"))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak_x.upgrade() {
                            view.update(cx, |view, cx| view.hide_notice(kind, cx));
                        }
                    })
                    .child("x"),
            )
            .into_any_element()
    }
}