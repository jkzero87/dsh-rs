//! The composer's `@`/`/` popup: its rows and their labels.
use super::*;

impl ChatView {
    /// The `@`/`/` popup drawn above the text box, or `None` when it is closed
    /// or has no rows. Each row: the file name (or the command word) in ink —
    /// the matched letters in cyan — with the folder (or the description) in
    /// muted type at the right edge. The selected row carries the cyan wash and
    /// a click accepts that row.
    pub(super) fn popup_element(&self, weak: WeakEntity<ChatView>) -> Option<AnyElement> {
        if !self.popup.is_open() || self.popup.items.is_empty() {
            return None;
        }
        let selected = self.popup.selected;
        let mut popup = div()
            .absolute()
            .bottom_full()
            .left_0()
            .right_0()
            .mb(px(6.))
            .bg(theme::nn_card_solid())
            .border_1()
            .border_color(theme::nn_line())
            .rounded(px(8.))
            .overflow_hidden()
            .shadow(vec![BoxShadow::new(
                px(0.),
                px(4.),
                Hsla::from(rgb(0x000000)).alpha(0.5),
            )
            .blur_radius(px(14.))]);
        for (index, item) in self.popup.items.iter().enumerate() {
            let row_weak = weak.clone();
            let row_bg = if index == selected {
                theme::nn_accent()
            } else {
                Hsla::transparent_black()
            };
            let row = div()
                .id(format!("popup-row-{index}"))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_3()
                .px(theme::DOCK_CHIP_PAD_X)
                .py(px(5.))
                .cursor_pointer()
                .bg(row_bg)
                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let Some(view) = row_weak.upgrade() else {
                        return;
                    };
                    view.update(cx, |view, cx| {
                        view.popup.selected = index;
                        view.accept_popup(window, cx);
                    });
                })
                .child(self.popup_label(item))
                .when(!item.detail.is_empty(), |this| {
                    this.child(
                        div()
                            .flex_shrink_0()
                            .text_sm()
                            .text_color(theme::nn_dim_ink())
                            .child(item.detail.clone()),
                    )
                });
            popup = popup.child(row);
        }
        Some(popup.into_any_element())
    }

    /// One popup row's label: the matched byte ranges of the file name (or the
    /// whole command word) in cyan, the rest in ink. Slicing goes through
    /// `str::get` so a range that is not on a char boundary can never panic.
    fn popup_label(&self, item: &popup::PopupItem) -> AnyElement {
        let len = item.label.len();
        let mut spans: Vec<AnyElement> = Vec::new();
        let mut last = 0usize;
        for range in &item.matched {
            let start = range.start.min(len);
            let end = range.end.clamp(start, len);
            if let Some(text) = item.label.get(last..start) {
                if !text.is_empty() {
                    spans.push(self.popup_span(text, false));
                }
            }
            if let Some(text) = item.label.get(start..end) {
                if !text.is_empty() {
                    spans.push(self.popup_span(text, true));
                }
            }
            last = end;
        }
        if let Some(text) = item.label.get(last..len) {
            if !text.is_empty() {
                spans.push(self.popup_span(text, false));
            }
        }
        if spans.is_empty() {
            spans.push(self.popup_span("", false));
        }
        div().flex().flex_row().min_w_0().children(spans).into_any_element()
    }

    fn popup_span(&self, text: &str, cyan: bool) -> AnyElement {
        let color = if cyan {
            theme::nn_cyan()
        } else {
            theme::nn_ink()
        };
        div()
            .text_sm()
            .text_color(color)
            .child(text.to_string())
            .into_any_element()
    }
}
