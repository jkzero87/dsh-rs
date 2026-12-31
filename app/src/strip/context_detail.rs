//! The CONTEXT detail block the dock opens: header, chart, columns and rows.
use super::*;

/// The context detail task: the block a click on the CONTEXT cell opens —
/// inside the dock, directly above the CONTEXT cell, as wide as the cell's
/// column (New dock step 1/3: the CONTEXT part's first child). The CONTEXT
/// tint as background, the cells' 18 px of padding, and a 1 px
/// `dock_cell_sep` line under it. With the session's `context_parts`: the
/// chart of the history, the two columns of rows (the six kinds and what
/// weighs the most in the context now) and the "Compact now" button.
/// Without them: one muted line — the count appears after the next reply.
/// Probed as `context-detail`.
///
/// The open block must not push the cells out of a short window: it carries
/// `max_height` — 40% of the window height, from the caller — and scrolls
/// vertically inside itself when its content is taller. In a window tall
/// enough the cap never bites and the block looks as it always did.
pub(super) fn context_detail_block(
    parts: Option<&ContextParts>,
    history: &[ContextParts],
    largest: &[(String, u64)],
    running: bool,
    weak: WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    max_height: Pixels,
) -> AnyElement {
    let content: Div = match parts {
        Some(parts) => div()
            .flex()
            .flex_col()
            .gap_2()
            .child(context_detail_header(running, weak.clone(), probe))
            .child(context_detail_chart(parts, history, probe))
            .child(context_detail_columns(parts, largest, &weak, probe)),
        None => div().child(
            div()
                .whitespace_nowrap()
                .font_family(theme::DOSSIS_FAMILY)
                .font_weight(FontWeight::MEDIUM)
                .text_size(theme::DOCK_DETAIL_SIZE)
                .text_color(theme::dock_cell_muted())
                .child("The count appears after the next reply."),
        ),
    };
    div()
        .on_prepaint(probe_hook(probe, "context-detail".into()))
        .flex()
        .flex_col()
        .w_full()
        // The short-window fix: the block never grows past its share of the
        // window; the content taller than that scrolls inside it.
        .max_h(max_height)
        .overflow_y_scrollbar()
        .child(
            div()
                .w_full()
                .bg(theme::dock_cell_context_tint())
                .px(theme::DOCK_CELL_PADDING)
                .py(theme::DOCK_CELL_PADDING)
                .flex()
                .flex_col()
                .child(content),
        )
        .child(div().w_full().h(px(1.)).bg(theme::dock_cell_sep()))
        .into_any_element()
}

/// The context detail task's header row: the "CONTEXT PER STEP" title and,
/// at the right, the "Compact now" button — the look of the dock's other
/// controls (`DOCK_CONTROL_H` high), which calls `send_compact` with
/// `from_button` true. While a turn runs its text is "Compact after this
/// turn", because the engine queues it. Probed as `context-detail-button`.
/// The 2026-12-24 visual fix: the button carries a 1 px border in the
/// context colour at alpha 0.5 and its fill at alpha 0.10 (0.20 on hover) —
/// before it had no border and no fill, so it did not look like a button.
fn context_detail_header(
    running: bool,
    weak: WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    let label = if running {
        "Compact after this turn"
    } else {
        "Compact now"
    };
    let context = theme::dock_cell_context_color();
    let weak_btn = weak;
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .child(
            div()
                .whitespace_nowrap()
                .font_family(theme::MONO)
                .font_weight(FontWeight::NORMAL)
                .text_size(theme::DOCK_LABEL_SIZE)
                .text_color(theme::dock_cell_context_color())
                .child("CONTEXT PER STEP"),
        )
        .child(
            div()
                .id("context-summarize")
                .on_prepaint(probe_hook(probe, "context-detail-button".into()))
                .cursor_pointer()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .h(theme::DOCK_CONTROL_H)
                .text_size(px(15.))
                .rounded(px(6.))
                .px(theme::DOCK_CHIP_PAD_X)
                .border_1()
                .border_color(context.alpha(0.5))
                .bg(context.alpha(0.10))
                .text_color(theme::dock_cell_context_color())
                .hover(move |style| style.bg(context.alpha(0.20)))
                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    if let Some(view) = weak_btn.upgrade() {
                        view.update(cx, |view, cx| {
                            if let Some(session_id) = view.active.clone() {
                                view.send_compact(&session_id, None, true, window, cx);
                            }
                        });
                    }
                })
                .child(label),
        )
}

/// The context detail task's chart, the 2026-12-24 chart task: one column
/// per step — the session's `context_history` parts, the newest at the
/// right edge — on 120 equal slots filled from the right, like
/// [`strip_columns_chart`], on the `dock_bar_track` colour. Each column is
/// a stack of its kinds, from the bottom up in the order of [`strip_kinds`]
/// — files, thinking, actions, yours, notes, rules — each piece its tokens
/// / window of the 72 px, in the kind's colour; a kind at zero draws no
/// piece. The newest column keeps its colours at full strength, the older
/// ones at opacity 0.75. A column 4 px wide or more leaves 1 px of the
/// track visible between columns, so the steps can be told apart; below
/// that, no gap. The amber line is 2 px high, in front of the columns,
/// absolutely placed at compact_at / window from the bottom — where the
/// engine summarizes. Probed as `context-detail-chart` and
/// `context-detail-mark`.
fn context_detail_chart(
    parts: &ContextParts,
    history: &[ContextParts],
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    const SLOTS: usize = 120;
    const CHART_H: f32 = 72.;
    // The engine guarantees a window above zero (`context_parts_from`
    // rejects it), so the divisions never divide by zero.
    let window = parts.window.max(1) as f64;
    // The gap decision: the 120 slots share the chart's width — the chat
    // column's width (the dock spans it edge to edge) minus the detail
    // block's two 18 px paddings — read from the previous frame's probe,
    // like `current_reading_width` reads the chat column; a missing probe
    // (the first frame) means roomy. A column 4 px wide or more leaves
    // 1 px of the track visible between columns; below that, no gap.
    let chart_w = probe
        .borrow()
        .get("chat-column")
        .map(|b| f32::from(b.size.width))
        .unwrap_or(f32::MAX)
        - 2. * f32::from(theme::DOCK_CELL_PADDING);
    let gap = if chart_w / SLOTS as f32 >= 4. { 1. } else { 0. };
    let mut chart = div()
        .on_prepaint(probe_hook(probe, "context-detail-chart".into()))
        .w_full()
        .h(px(CHART_H))
        .rounded(px(3.))
        .bg(theme::dock_bar_track())
        .relative()
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_end()
        .when(gap > 0., |this| this.gap(px(gap)));
    // The history shows the last 120 steps; the newest sits at the right
    // edge, like the SPEED chart's columns.
    let shown = &history[history.len().saturating_sub(SLOTS)..];
    for slot in 0..SLOTS {
        // Counting from the right, slot `SLOTS - 1` is the newest step:
        // its parts sit `SLOTS - 1 - slot` slots from the right edge, when
        // the history holds that many steps.
        let offset = (SLOTS - 1 - slot) as isize;
        let child = if offset < shown.len() as isize {
            let step = shown[shown.len() - 1 - offset as usize];
            // The step's own window: the engine's window at that step.
            let step_window = step.window.max(1) as f64;
            // The stack, bottom up in the order of `strip_kinds`: the
            // flex column lays its children top down, so the kinds go in
            // reverse — files at the bottom, rules at the top. The newest
            // column keeps its colours at full strength; the older ones
            // take opacity 0.75.
            let opacity = if offset == 0 { 1.0 } else { 0.75 };
            let mut column = div().w_full().flex().flex_col();
            for (_key, _name, _explanation, color, tokens) in
                strip_kinds(&step).into_iter().rev()
            {
                if tokens == 0 {
                    continue;
                }
                let height = (tokens as f64 / step_window).clamp(0.0, 1.0) as f32 * CHART_H;
                column = column.child(div().w_full().h(px(height)).bg(color.alpha(opacity)));
            }
            Some(column)
        } else {
            None
        };
        // One of the 120 slots: equal width, the column (when the slot
        // holds a step) filling it from the bottom. Empty slots stay
        // empty.
        chart = chart.child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_end()
                .children(child),
        );
    }
    // The amber line: where the engine summarizes, from the bottom — in
    // front of the columns, 2 px high.
    let mark = (parts.compact_at as f64 / window).clamp(0.0, 1.0) as f32;
    chart = chart.child(
        div()
            .on_prepaint(probe_hook(probe, "context-detail-mark".into()))
            .absolute()
            .left_0()
            .w_full()
            .h(px(2.))
            .bottom(px(mark * CHART_H))
            .bg(theme::nn_amber()),
    );
    chart
}

/// The context detail task's two columns under the chart: the six kind
/// rows ("BY KIND") at the left and what weighs the most in the context now
/// ("LARGEST IN THE CONTEXT") at the right — equal width, 32 px between.
/// Each column carries its title in the look of "CONTEXT PER STEP", so the
/// rows of both columns start at the same height.
fn context_detail_columns(
    parts: &ContextParts,
    largest: &[(String, u64)],
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    fn column(title: &'static str, rows: Div) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .whitespace_nowrap()
                    .font_family(theme::MONO)
                    .font_weight(FontWeight::NORMAL)
                    .text_size(theme::DOCK_LABEL_SIZE)
                    .text_color(theme::dock_cell_context_color())
                    .child(title),
            )
            .child(rows)
    }
    div()
        .flex()
        .flex_row()
        .w_full()
        .gap(px(32.))
        .child(column("BY KIND", context_detail_rows(parts, probe)))
        .child(column(
            "LARGEST IN THE CONTEXT",
            context_detail_largest(largest, parts.window, weak, probe),
        ))
}

/// Whether a label is a file path rather than a command or a tool name: it
/// carries a `/` and no whitespace. A path that does not fit loses its
/// beginning, not its end — the file name is what matters — so its ellipsis
/// sits at the start; anything else (a command, a tool name) keeps its
/// beginning, its ellipsis at the end.
fn label_is_path(label: &str) -> bool {
    label.contains('/') && !label.chars().any(char::is_whitespace)
}

/// The context detail task's right column: up to six rows — what weighs the
/// most in the context now, largest first, each with its tokens and the
/// percent of the window. A row is 22 px like a kind row: the label in the
/// MONO family at DOCK_LABEL_SIZE taking the free width, then the tokens
/// and the percent in the kind rows' fixed widths. Every row is probed as
/// `context-detail-largest-row-{n}`; the column as
/// `context-detail-largest`. With an empty list, one muted line.
fn context_detail_largest(
    largest: &[(String, u64)],
    window: u64,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    if largest.is_empty() {
        return div()
            .on_prepaint(probe_hook(probe, "context-detail-largest".into()))
            .w_full()
            .h(px(22.))
            .flex()
            .items_center()
            .child(
                div()
                    .whitespace_nowrap()
                    .font_family(theme::DOSSIS_FAMILY)
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(theme::DOCK_DETAIL_SIZE)
                    .text_color(theme::dock_cell_muted())
                    .child("Nothing yet."),
            );
    }
    // The engine guarantees a window above zero (`context_parts_from`
    // rejects it), so the percent never divides by zero.
    let window = window.max(1) as f64;
    let mut rows = div()
        .on_prepaint(probe_hook(probe, "context-detail-largest".into()))
        .flex()
        .flex_col()
        .w_full();
    for (index, (label, tokens)) in largest.iter().enumerate() {
        let percent = ((*tokens as f64 / window) * 100.0).round() as u64;
        let key = format!("context-detail-largest-row-{index}");
        rows = rows.child(
            div()
                .on_prepaint(probe_hook(probe, key))
                .w_full()
                .h(px(22.))
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                // The label: it takes the free width; one that does not fit
                // loses its beginning when it is a path, its end otherwise.
                .child(largest_label(label, index, weak))
                // The tokens and the percent, in the kind rows' fixed
                // widths, right-aligned.
                .child(
                    div()
                        .w(px(56.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_DETAIL_SIZE)
                        .text_color(theme::dock_cell_muted())
                        .child(state::short_number(*tokens)),
                )
                .child(
                    div()
                        .w(px(44.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_DETAIL_SIZE)
                        .text_color(theme::dock_cell_muted())
                        .child(format!("{percent}%")),
                ),
        );
    }
    rows
}

/// The "LARGEST IN THE CONTEXT" row's label (file panel part 1): the path
/// look as today — free width, cut at its beginning when it is a path. A
/// label that passes [`label_is_path`] is clickable in the same way as the
/// transcript's argument — pointer cursor, underlined and cyan on hover —
/// and the click opens the file beside the chat at line 1; a relative
/// label joins the session's folder ([`ChatView::title_status_folder`]).
fn largest_label(label: &str, index: usize, weak: &WeakEntity<ChatView>) -> AnyElement {
    let base = || {
        div()
            .flex_1()
            .min_w_0()
            .whitespace_nowrap()
            .overflow_hidden()
            .when(label_is_path(label), |this| this.text_ellipsis_start())
            .when(!label_is_path(label), |this| this.text_ellipsis())
            .font_family(theme::MONO)
            .font_weight(FontWeight::NORMAL)
            .text_size(theme::DOCK_LABEL_SIZE)
            .text_color(theme::nn_ink())
            .child(label.to_string())
    };
    if !label_is_path(label) {
        return base().into_any_element();
    }
    let path = label.to_string();
    let weak = weak.clone();
    base()
        .id(format!("context-largest-file-{index}"))
        .cursor_pointer()
        .hover(|style| style.text_color(theme::nn_cyan()).underline())
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            if let Some(view) = weak.upgrade() {
                view.update(cx, |view, cx| {
                    // A relative label joins the session's folder.
                    let folder = view.title_status_folder();
                    let full = if std::path::Path::new(&path).is_absolute() {
                        path.clone()
                    } else {
                        std::path::Path::new(&folder)
                            .join(&path)
                            .to_string_lossy()
                            .into_owned()
                    };
                    view.open_file(full, 1, None, cx);
                });
            }
        })
        .into_any_element()
}

/// The context detail task's six kind rows ("BY KIND") — one per kind of
/// content, in the bar's order, all six always shown, also at 0: the
/// legend's square, the name, the muted explanation taking the free width,
/// and at the right edge the tokens and the percent of the window in fixed
/// widths, right-aligned. Detail font and size, 22 px per row. Every row
/// is probed as `context-detail-row-{key}` for the layout tests.
fn context_detail_rows(
    parts: &ContextParts,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    // The engine guarantees a window above zero (`context_parts_from`
    // rejects it), so the percent never divides by zero.
    let window = parts.window.max(1) as f64;
    let mut rows = div().flex().flex_col().w_full();
    for (kind, name, explanation, color, tokens) in strip_kinds(parts) {
        let percent = ((tokens as f64 / window) * 100.0).round() as u64;
        let key = format!("context-detail-row-{kind}");
        // The percent's own box, so the layout tests can check that every
        // row's percent ends at the same x.
        let percent_key = format!("context-detail-percent-{kind}");
        rows = rows.child(
            div()
                .on_prepaint(probe_hook(probe, key))
                .w_full()
                .h(px(22.))
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                // The legend's square: 8 px, radius 2, the kind's colour.
                .child(
                    div()
                        .w(px(8.))
                        .h(px(8.))
                        .rounded(px(2.))
                        .flex_shrink_0()
                        .bg(color),
                )
                // The name.
                .child(
                    div()
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_DETAIL_SIZE)
                        .text_color(theme::nn_ink())
                        .child(name),
                )
                // The muted explanation: it takes the free width and
                // shrinks with an ellipsis.
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_DETAIL_SIZE)
                        .text_color(theme::dock_cell_muted())
                        .child(explanation),
                )
                // The tokens and the percent of the window, at the right
                // edge, in fixed widths so every row's numbers line up.
                .child(
                    div()
                        .w(px(56.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_DETAIL_SIZE)
                        .text_color(theme::dock_cell_muted())
                        .child(state::short_number(tokens)),
                )
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, percent_key))
                        .w(px(44.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_DETAIL_SIZE)
                        .text_color(theme::dock_cell_muted())
                        .child(format!("{percent}%")),
                ),
        );
    }
    rows
}
