use super::state::ContextParts;
use super::*;
use gpui_kit::component::SemanticThemeTokens;

/// Status strip task STEP 3: the tooltip entity of the dock cells. The
/// 2026-12-24 task: CONTEXT explains the parts bar and its amber mark,
/// SPEED carries the read and cached figures — the one number the cells do
/// not show: "1.5M read · 38.5M more came from the cache". Dock-polish task
/// STEP 3: the card carries the window's font family set on itself, and
/// every text its explicit colour — [`strip_tooltip_lines`] is the single
/// source the contrast test in layout_test.rs walks.
pub(crate) struct StripTooltip {
    pub(crate) text: String,
}

/// The tooltip's text as it draws: one line per newline-separated segment,
/// each with its explicit colour. A text without a newline draws as the one
/// line it always was.
pub(crate) fn strip_tooltip_lines(text: &str) -> Vec<(String, Hsla)> {
    text.split('\n')
        .map(|line| (line.to_string(), theme::nn_dim_ink()))
        .collect()
}

impl Render for StripTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(420.))
            .px_3()
            .py_2()
            .bg(theme::nn_card_solid())
            .border_1()
            .border_color(theme::nn_line())
            .rounded(px(6.))
            .text_sm()
            .font_family(theme::DOSSIS_FAMILY)
            .children(
                strip_tooltip_lines(&self.text)
                    .into_iter()
                    .map(|(text, color)| div().text_color(color).child(text)),
            )
    }
}

/// New dock step 1/3: what [`ChatView::status_strip`] hands to its caller.
/// The empty session, connecting and stopped states keep their one muted
/// line ([`StripParts::Line`]). A session with messages gives the two parts
/// apart ([`StripParts::Cells`]): the CONTEXT part — the detail block when
/// it is open, then the CONTEXT cell — and the SPEED cell. The bottom dock
/// places each one: at 700 px of dock or more, the CONTEXT part at the
/// bottom of the left column and the SPEED cell at the right, as tall as
/// the whole row; under 700 px, the two parts side by side at the bottom,
/// as today.
pub(crate) enum StripParts {
    /// The one-line status of an empty session, connecting or stopped.
    Line(AnyElement),
    /// The CONTEXT part (with its detail block) and the SPEED cell, apart.
    Cells {
        context: AnyElement,
        speed: AnyElement,
    },
}

/// Window dock task STEP 3: what a cell draws where the old 3 px bar sat.
/// The 2026-12-24 task: two cells — CONTEXT at two thirds of the width,
/// SPEED the rest — so every bar is a relative length and follows its
/// cell's width.
enum StripBar {
    /// A single fill at `fill` of the track — solid `color`, or a left-to-
    /// right `from` → `to` gradient when `gradient` is `Some`. CONTEXT
    /// keeps it for a session without a count: an old session, or one
    /// just summarized.
    Fill(f64, Hsla, Option<(Hsla, Hsla)>),
    /// The 2026-12-24 task: CONTEXT's stacked bar — one segment per kind
    /// of content in `parts`, each as wide as its share of the window, and
    /// the amber mark where the engine summarizes.
    Parts(ContextParts),
    /// A column chart (SPEED) of the session's last 30 step rates, oldest
    /// first, each column scaled to their maximum; the newest column is
    /// brighter. A session with none shows the empty track.
    Columns(Vec<u32>),
}

/// A bounds probe callback for [`strip_cell`] and the SPEED chart: the
/// layout tests read the captured bounds after a draw (dock-polish task
/// STEP 1). The key is baked in so every row of every cell has its own.
fn probe_hook(
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    key: String,
) -> impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static {
    let probe = probe.clone();
    move |bounds, _, _| {
        probe.borrow_mut().insert(key.clone(), bounds);
    }
}

/// Dock cells task STEP 2: the label and the value of a cell's first row sit
/// on one baseline. GPUI's flex layout never reports a text baseline to
/// taffy (its measure returns a size only), so `items_baseline()` degenerates
/// to start alignment; the baselines are met by hand instead. Both texts draw
/// at the shared line height [`theme::DOCK_CELL_ROW1_L`]: the value (the
/// larger text) sits at the row's top and the label is pushed down by the
/// difference of the two fonts' baseline offsets at that line height. The
/// 2026-12-24 task adds a third text — the muted detail after the label —
/// on the same baseline. Returns `(label drop, muted drop, row height)` —
/// the row height fits the lower of the two line boxes, the same in every
/// cell because the fonts and sizes are fixed.
fn row1_baseline(window: &Window) -> (Pixels, Pixels, Pixels) {
    let ts = window.text_system();
    let mut label_font = font(theme::MONO);
    label_font.weight = FontWeight::NORMAL;
    let mut value_font = font(theme::DOSSIS_FAMILY);
    value_font.weight = FontWeight::MEDIUM;
    let baseline_label =
        f32::from(ts.baseline_offset(
            ts.resolve_font(&label_font),
            theme::DOCK_LABEL_SIZE,
            theme::DOCK_CELL_ROW1_L,
        ));
    let baseline_value = f32::from(ts.baseline_offset(
        ts.resolve_font(&value_font),
        theme::DOCK_VALUE_SIZE,
        theme::DOCK_CELL_ROW1_L,
    ));
    // The 2026-12-24 task: the muted text after the label draws in the
    // detail font at the detail size; it joins the value's baseline too.
    let baseline_muted = f32::from(ts.baseline_offset(
        ts.resolve_font(&value_font),
        theme::DOCK_DETAIL_SIZE,
        theme::DOCK_CELL_ROW1_L,
    ));
    let drop = (baseline_value - baseline_label).max(0.0);
    let muted_drop = (baseline_value - baseline_muted).max(0.0);
    let row_h = f32::from(theme::DOCK_CELL_ROW1_H)
        .max(drop + f32::from(theme::DOCK_CELL_ROW1_L))
        .ceil();
    (px(drop), px(muted_drop), px(row_h))
}

/// Status strip task STEP 3, window dock task STEP 3, dock-polish task
/// STEP 1, dock cells task STEP 2: one cell of the dock — three rows at fixed
/// heights, the same in the two cells. Row 1: the small HUD label in the
/// cell's colour (13 px) at the left edge, right after it — the 2026-12-24
/// task — a muted text in the detail font and size (15 px
/// `#A8C6CC`, empty for SPEED) that shrinks with an ellipsis, and the main
/// value (24 px, `nn_ink` unless the caller passes amber) ending at the
/// right padding, on one baseline. Row 2: the bar in its fixed-height row
/// (16 px; the thin bars centred in it). Row 3: the detail in two parts, one
/// at the left edge and one at the right (15 px `#A8C6CC`) — or, when the
/// cell has a legend (CONTEXT), the legend in place of the two detail
/// texts. The cell keeps 18 px of padding inside; the cells fill the dock
/// edge to edge and down to the window's bottom edge. Every row is a fixed
/// height, so the cells keep the same height whatever they show.
///
/// The 2026-12-24 task: `width` is the cell's width (`Some` for CONTEXT,
/// two thirds of the row, with `flex_shrink_0`; `None` for SPEED, which
/// takes the rest with `flex_1`).
#[allow(clippy::too_many_arguments)]
fn strip_cell(
    cell: &str,
    label: &str,
    // The 2026-12-26 task: the element beside the label (the narrow
    // dock's SPEED lamp); `None` keeps today's label-first row.
    lead: Option<Div>,
    detail_muted: String,
    // The main value as an element — the dock task: during a two-agent
    // turn the CONTEXT cell's value carries the letters in their
    // agents' needle colours ([`pair_join_row`]); a plain text wraps in
    // `div().child(text)`.
    value: Div,
    value_color: Hsla,
    bar: StripBar,
    detail_left: String,
    detail_right: String,
    legend: Option<Div>,
    tint: Hsla,
    label_color: Hsla,
    width: Option<DefiniteLength>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    window: &Window,
) -> Div {
    let (label_drop, muted_drop, row1_h) = row1_baseline(window);
    div()
        .on_prepaint(probe_hook(probe, format!("cell-{cell}")))
        .when_some(width, |this, w| this.w(w).flex_shrink_0())
        .when(width.is_none(), |this| this.flex_1())
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .bg(linear_gradient(
            180.,
            linear_color_stop(tint, 0.),
            linear_color_stop(theme::dock_bg_bottom(), 1.),
        ))
        .px(theme::DOCK_CELL_PADDING)
        .py(theme::DOCK_CELL_PADDING)
        // Row 1: the label at the left edge, the muted detail right after
        // it, the value ending at the right padding, on one baseline (the
        // label pushed down by `label_drop`, the muted text by
        // `muted_drop`). The context detail task: 12 px between the label
        // and the muted text — they touched ("CONTEXT46K of 131K"); the
        // label keeps its width, only the muted text shrinks (ellipsis).
        .child(
            div()
                .on_prepaint(probe_hook(probe, format!("cell-{cell}-row1")))
                .flex()
                .flex_row()
                .w_full()
                .h(row1_h)
                .items_start()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .min_w_0()
                        .gap_3()
                        // The 2026-12-26 task: the lamp beside the label
                        // in the narrow dock — first in the row, before
                        // the SPEED word.
                        .when_some(lead, |this, lead| this.child(lead))
                        .child(
                            div()
                                .on_prepaint(probe_hook(
                                    probe,
                                    format!("cell-{cell}-label"),
                                ))
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .mt(label_drop)
                                .font_family(theme::MONO)
                                .font_weight(FontWeight::NORMAL)
                                .text_size(theme::DOCK_LABEL_SIZE)
                                .line_height(theme::DOCK_CELL_ROW1_L)
                                .text_color(label_color)
                                .child(label.to_string()),
                        )
                        .when(!detail_muted.is_empty(), |this| {
                            this.child(
                                div()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .mt(muted_drop)
                                    .font_family(theme::DOSSIS_FAMILY)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(theme::DOCK_DETAIL_SIZE)
                                    .line_height(theme::DOCK_CELL_ROW1_L)
                                    .text_color(theme::dock_cell_muted())
                                    .child(detail_muted.clone()),
                            )
                        }),
                )
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, format!("cell-{cell}-value")))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_VALUE_SIZE)
                        .line_height(theme::DOCK_CELL_ROW1_L)
                        .text_color(value_color)
                        .child(value),
                ),
        )
        .child(strip_bar_row(&bar, cell, probe))
        // Row 3: the legend when the cell has one (CONTEXT), in place of
        // the two detail texts; else the detail in two parts — one at the
        // left edge, one at the right. The left part shrinks first
        // (ellipsis); the right keeps its width. A fixed height keeps the
        // cells equal.
        .child(match legend {
            Some(legend) => div()
                .on_prepaint(probe_hook(probe, format!("cell-{cell}-detail")))
                .w_full()
                .h(theme::DOCK_CELL_ROW3_H)
                .overflow_hidden()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_3p5()
                .child(legend),
            None => div()
                .on_prepaint(probe_hook(probe, format!("cell-{cell}-detail")))
                .flex()
                .flex_row()
                .w_full()
                .h(theme::DOCK_CELL_ROW3_H)
                .items_center()
                .justify_between()
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, format!("cell-{cell}-detail-left")))
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_DETAIL_SIZE)
                        .line_height(theme::DOCK_CELL_ROW3_H)
                        .text_color(theme::dock_cell_muted())
                        .child(detail_left),
                )
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, format!("cell-{cell}-detail-right")))
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_DETAIL_SIZE)
                        .line_height(theme::DOCK_CELL_ROW3_H)
                        .text_color(theme::dock_cell_muted())
                        .child(detail_right),
                ),
        })
}

/// The cell's bar row: one fixed height (16 px, dock-polish task STEP 1) so
/// the cells' bar rows sit at the same height, whatever the bar. The thin
/// bars (6 px) are centred in it; the SPEED chart fills the row; the
/// 2026-12-24 task's parts bar is a 10 px track centred in the row, with
/// the amber mark spanning the full 16 px.
fn strip_bar_row(
    bar: &StripBar,
    cell: &str,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    div()
        .on_prepaint(probe_hook(probe, format!("cell-{cell}-bar")))
        .w_full()
        .h(theme::DOCK_BAR_ROW_H)
        .flex()
        .flex_row()
        .items_center()
        .child(match bar {
            StripBar::Fill(fill, color, gradient) => strip_bar(*fill, *color, *gradient),
            StripBar::Parts(parts) => strip_parts_bar(parts, cell, probe),
            StripBar::Columns(rates) => {
                // The narrow dock stays exactly as it is: the track fills
                // the row, the slots touch, no gap, no line.
                strip_columns_chart(rates, cell, theme::DOCK_BAR_ROW_H, None, probe)
            }
        })
}

/// Window dock task STEP 3: the bar — a 6 px track (`#12303A`, radius 3)
/// with the fill at `fill` of the track's width, in `color` or in the
/// `from` → `to` gradient (CONTEXT).
fn strip_bar(fill: f64, color: Hsla, gradient: Option<(Hsla, Hsla)>) -> Div {
    let fill = fill.clamp(0.0, 1.0) as f32;
    let fill_bg: Background = match gradient {
        Some((from, to)) => linear_gradient(
            90.,
            linear_color_stop(from, 0.),
            linear_color_stop(to, 1.),
        ),
        None => color.into(),
    };
    div()
        .w_full()
        .h(px(6.))
        .rounded(px(3.))
        .bg(theme::dock_bar_track())
        .overflow_hidden()
        .child(div().w(relative(fill)).h(px(6.)).bg(fill_bg))
}

/// The 2026-12-24 task: the CONTEXT cell's stacked bar — one segment per
/// kind of content, in the bar's order (files, thinking, actions, yours,
/// notes, rules), each as wide as its tokens / window, and the amber mark
/// (`nn_amber`) — 2 px wide, the full 16 px row high — absolutely placed at
/// compact_at / window. The mark's place and every segment's share are
/// clamped to the bar; a part above zero tokens draws its segment, the
/// others draw none. `cell` is the CONTEXT cell's key; every segment is
/// probed as `cell-{cell}-part-{name}` and the mark as `cell-{cell}-mark`
/// for the layout tests.
/// The context detail task: the six kinds of content in the bar's order —
/// key (the probe's suffix), name (the legend's label), explanation (the
/// detail row's muted text), colour and tokens. The three places that
/// listed the kinds — the parts bar, the legend and the detail rows — read
/// this one function.
fn strip_kinds(
    parts: &ContextParts,
) -> [(&'static str, &'static str, &'static str, Hsla, u64); 6] {
    [
        (
            "files",
            "Files",
            "what the tools returned",
            theme::dock_part_files(),
            parts.files,
        ),
        (
            "thinking",
            "Thinking",
            "the model's reasoning",
            theme::dock_part_thinking(),
            parts.thinking,
        ),
        (
            "actions",
            "Actions",
            "its replies and tool calls",
            theme::dock_part_actions(),
            parts.actions,
        ),
        (
            "yours",
            "You",
            "your messages",
            theme::dock_part_yours(),
            parts.yours,
        ),
        (
            "notes",
            "Notes",
            "summaries and the notebook",
            theme::dock_part_notes(),
            parts.notes,
        ),
        (
            "rules",
            "Rules",
            "instructions and tools",
            theme::dock_part_rules(),
            parts.rules,
        ),
    ]
}

fn strip_parts_bar(
    parts: &ContextParts,
    cell: &str,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    // The kinds in the bar's order: key, colour, tokens.
    let kinds = strip_kinds(parts);
    // The 10 px track, centred in the 16 px row; the segments touch, the
    // empty remainder stays the track colour.
    let mut track = div()
        .w_full()
        .h(px(10.))
        .rounded(px(3.))
        .bg(theme::dock_bar_track())
        .overflow_hidden()
        .flex()
        .flex_row();
    for (key, _name, _explanation, color, tokens) in kinds {
        if tokens == 0 {
            continue;
        }
        let share = (tokens as f64 / parts.window as f64).clamp(0.0, 1.0) as f32;
        let key = format!("cell-{cell}-part-{key}");
        track = track.child(
            div()
                .on_prepaint(probe_hook(probe, key))
                .w(relative(share))
                .h(px(10.))
                .flex_shrink_0()
                .bg(color),
        );
    }
    let mark_at = (parts.compact_at as f64 / parts.window as f64).clamp(0.0, 1.0) as f32;
    div()
        .w_full()
        .h(theme::DOCK_BAR_ROW_H)
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .child(track)
        .child(
            div()
                .on_prepaint(probe_hook(probe, format!("cell-{cell}-mark")))
                .absolute()
                .left(relative(mark_at))
                .w(px(2.))
                .h(theme::DOCK_BAR_ROW_H)
                .bg(theme::nn_amber()),
        )
}

/// The 2026-12-24 task: the CONTEXT cell's row-3 legend — one item per kind
/// of content above zero tokens, in the bar's order: an 8 px square with
/// radius 2 in the kind's colour, the name and the tokens of the kind.
/// 6 px inside an item, 14 px between items; the items wrap inside the
/// fixed row height with overflow hidden, so an item that does not fit
/// disappears whole and is never cut in half. The 2026-12-24 visual fix:
/// the two texts of each item carry the row's line height
/// (`DOCK_CELL_ROW3_H`), so the 15 px texts sit in the 19 px row and the
/// "g" of "Thinking" keeps its tail. Each item is probed as
/// `cell-context-legend-item-{key}` for the layout test.
fn strip_legend(
    parts: &ContextParts,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    let kinds = strip_kinds(parts);
    let mut legend = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap_3p5();
    for (key, name, _explanation, color, tokens) in kinds {
        if tokens == 0 {
            continue;
        }
        let tokens = state::short_number(tokens);
        legend = legend.child(
            div()
                .on_prepaint(probe_hook(
                    probe,
                    format!("cell-context-legend-item-{key}"),
                ))
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .w(px(8.))
                        .h(px(8.))
                        .rounded(px(2.))
                        .flex_shrink_0()
                        .bg(color),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_DETAIL_SIZE)
                        .line_height(theme::DOCK_CELL_ROW3_H)
                        .text_color(theme::dock_cell_muted())
                        .child(name),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(theme::DOCK_DETAIL_SIZE)
                        .line_height(theme::DOCK_CELL_ROW3_H)
                        .text_color(theme::dock_cell_muted())
                        .child(tokens),
                ),
        );
    }
    legend
}

/// The SPEED cell's column chart (window dock task STEP 3, dock-polish task
/// STEP 1, the speed cell fix, the 2026-12-26 design task): the session's
/// step rates as columns — always 30 slots of equal width, filled from the
/// right: the newest rate sits at the right edge, empty slots stay empty.
/// `height` is the chart's height and the scale the columns fill.
/// `gap` is `None` in the narrow dock — the track fills `height`, the slots
/// touch, no line — and `Some(gap)` in the wide dock, where the slots stand
/// `gap` apart, there is no background track, and a 1 px line in
/// `dock_bar_track()` stands under the bars, inside `height` (the wide dock
/// passes 38 px, the narrow one [`theme::DOCK_BAR_ROW_H`]). Each column is
/// scaled to the maximum rate (a rate above zero always shows at least a
/// sliver); the newest column is the cell's colour (`#C95EFF`), the older
/// ones `#7D63E0` — the colours do not change. A session with none shows
/// the empty track. `cell` is the SPEED cell's key; every filled column
/// gets its bounds probed as `cell-{cell}-col-{slot}` for the layout tests
/// (dock-polish task STEP 1).
fn strip_columns_chart(
    rates: &[u32],
    cell: &str,
    height: Pixels,
    gap: Option<Pixels>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    const SLOTS: usize = 30;
    // The room the bars get: the whole chart in the narrow dock; in the
    // wide dock the 1 px line under the bars stands inside `height`.
    let bars_h = match gap {
        None => height,
        Some(_) => height - px(1.),
    };
    // The chart shows the last 30 rates; the newest sits at the right edge.
    let shown = &rates[rates.len().saturating_sub(SLOTS)..];
    let max = rates.iter().copied().max().unwrap_or(0);
    let mut slots = div()
        .w_full()
        .flex()
        .flex_row()
        .items_end()
        .when_some(gap, |this, gap| this.gap(gap));
    for slot in 0..SLOTS {
        // Counting from the right, slot `SLOTS - 1` is the newest sample:
        // the sample for this slot sits `SLOTS - 1 - slot` slots from the
        // right edge, when the chart holds that many samples.
        let offset = (SLOTS - 1 - slot) as isize;
        let child = if offset < shown.len() as isize {
            let rate = shown[shown.len() - 1 - offset as usize];
            // Scaled to their maximum; a small floor keeps a slow step
            // visible.
            let col_h = if max == 0 {
                0.
            } else {
                ((rate as f32 / max as f32).max(0.06)) * f32::from(bars_h)
            };
            let color = if offset == 0 {
                theme::dock_cell_speed_color()
            } else {
                theme::dock_speed_column()
            };
            let key = format!("cell-{cell}-col-{slot}");
            Some(
                div()
                    .on_prepaint(probe_hook(probe, key))
                    .w_full()
                    .h(px(col_h))
                    .bg(color),
            )
        } else {
            None
        };
        // One of the 30 slots: equal width, the column (when the slot holds
        // a sample) filling it from the bottom. Empty slots stay empty.
        slots = slots.child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_end()
                .children(child),
        );
    }
    match gap {
        // The narrow dock stays exactly as it was: the track fills the
        // height, the slots touch it, no line.
        None => slots
            .h(height)
            .rounded(px(3.))
            .bg(theme::dock_bar_track())
            .overflow_hidden(),
        // The wide dock: no background track; the bars stand on a 1 px
        // `dock_bar_track()` line under them, inside the 38 px.
        Some(_) => div()
            .w_full()
            .h(height)
            .flex()
            .flex_col()
            .child(slots.flex_1().min_h_0())
            .child(div().w_full().h(px(1.)).bg(theme::dock_bar_track())),
    }
}

/// The 1 px separator between two cells: `#123039`, full height (window
/// dock task STEP 3).
/// The 1 px `dock_cell_sep` line between the two parts. New dock step
/// 1/3: the dock places the parts apart and draws this line between them —
/// in the wide dock at the right of the left column, as tall as the whole
/// row; in the narrow dock between the two parts at the bottom.
pub(crate) fn strip_separator() -> Div {
    div().w_px().bg(theme::dock_cell_sep())
}

/// The dock task: the "A … · B …" join as elements — each segment's
/// letter in the agent's needle colour ([`theme::pair_needle_colors`],
/// the one shared source with the needles in gauge.rs and needle_view.rs),
/// the values and the separators in the row's own text colour, font and
/// size. `letter_probe` — the narrow dock's CONTEXT cell passes none.
fn pair_join_row(
    segments: &[(String, String)],
    letter_probe: Option<(&str, &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>)>,
) -> Div {
    let (needle_a, needle_b) = theme::pair_needle_colors();
    let mut row = div().flex().flex_row().whitespace_nowrap();
    for (i, (agent, text)) in segments.iter().enumerate() {
        if i > 0 {
            row = row.child(div().child(" · "));
        }
        let mut letter = div()
            .text_color(if agent == "B" { needle_b } else { needle_a })
            .child(format!("{agent} "));
        if let Some((key, probe)) = letter_probe {
            letter = letter.on_prepaint(probe_hook(
                probe,
                format!("cell-speed-{key}-letter-{agent}"),
            ));
        }
        row = row.child(letter).child(div().child(text.clone()));
    }
    row
}

/// The two-agent wide dock's CONTEXT cell: one header line — the CONTEXT
/// label and, once for both agents, the legend of the bar's parts (16 px
/// text, 10 px squares, one line), no figures — then one row per agent,
/// 34 px tall: the letter 28 px bold in its needle colour, the agent's
/// context bar of its own parts (the one-agent bar's colours, font and
/// compaction mark) 26 px tall with the limit mark as tall as the bar, and
/// its percent 28 px bold, right aligned, in the fixed width of "100%" —
/// both letters and both percents take a fixed width, so both bars start
/// and end at the same x. An agent with no data reads an empty bar and a
/// dash.
///
/// The cell takes the height the text box gives back: the one-agent cell
/// is 117 px and the dock keeps its 216 px while the pair cell sums to the
/// same 117 px — 12 px of padding (the 18 px the one-agent cell wears,
/// reduced — the gaps give way first, the numbers never), the 17 px header,
/// two 4 px gaps and the two 34 px rows.
fn pair_context_cell(
    rows: &[pair_state::PairAgentRow],
    window: &Window,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    // The percent column's fixed width: the shaped width of "100%" at
    // 28 px bold — the widest percent the dock promises. Both rows take
    // it, so both bars end at the same x.
    let ts = window.text_system();
    let mut pct_font = font(theme::DOSSIS_FAMILY);
    pct_font.weight = FontWeight::BOLD;
    let percent_w = f32::from(
        ts.layout_line(
            "100%",
            px(28.),
            &[TextRun {
                len: "100%".len(),
                font: pct_font,
                color: Hsla::transparent_black(),
                ..Default::default()
            }],
            None,
        )
        .width,
    );
    div()
        .on_prepaint(probe_hook(probe, "cell-context".into()))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.))
        .bg(linear_gradient(
            180.,
            linear_color_stop(theme::dock_cell_context_tint(), 0.),
            linear_color_stop(theme::dock_bg_bottom(), 1.),
        ))
        .px(theme::DOCK_CELL_PADDING)
        .py(px(12.))
        // The header: the CONTEXT label at the left edge, the parts legend
        // right after it, on one line. A fixed height keeps the cell compact.
        .child(
            div()
                .on_prepaint(probe_hook(probe, "cell-context-header".into()))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.))
                .w_full()
                .h(px(17.))
                .min_w_0()
                .child(
                    div()
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::MONO)
                        .font_weight(FontWeight::NORMAL)
                        .text_size(theme::DOCK_LABEL_SIZE)
                        .line_height(px(17.))
                        .text_color(theme::dock_cell_context_color())
                        .child("CONTEXT"),
                )
                .child(pair_context_legend()),
        )
        // The two agent rows, A first.
        .children(
            rows.iter()
                .map(|row| pair_context_agent_row(row, percent_w, probe)),
        )
}

/// The two-agent wide dock's CONTEXT header legend — the bar's parts
/// (Files, Thinking, Actions, You, Rules), once for both agents: a 10 px
/// square in the kind's colour and the name at 16 px, on one line, no
/// figures.
fn pair_context_legend() -> Div {
    let kinds = [
        ("Files", theme::dock_part_files()),
        ("Thinking", theme::dock_part_thinking()),
        ("Actions", theme::dock_part_actions()),
        ("You", theme::dock_part_yours()),
        ("Rules", theme::dock_part_rules()),
    ];
    let mut legend = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .min_w_0()
        .overflow_hidden();
    for (name, color) in kinds {
        legend = legend.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .flex_shrink_0()
                .child(
                    div()
                        .w(px(10.))
                        .h(px(10.))
                        .rounded(px(2.))
                        .flex_shrink_0()
                        .bg(color),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(16.))
                        .line_height(px(17.))
                        .text_color(theme::dock_cell_muted())
                        .child(name),
                ),
        );
    }
    legend
}

/// One agent's row in the two-agent wide dock's CONTEXT cell — 34 px tall:
/// the letter 28 px bold in its needle colour in a fixed 34 px box ("A "
/// and "B " shape the same, 33.6 px), the agent's context bar, and its
/// percent 28 px bold right aligned in `percent_w`, the fixed width of
/// "100%" (a dash with no data). The whole row carries the agent's tooltip
/// — the values out of the main view.
fn pair_context_agent_row(
    row: &pair_state::PairAgentRow,
    percent_w: f32,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> impl IntoElement {
    let (needle_a, needle_b) = theme::pair_needle_colors();
    let letter_color = if row.agent == "B" { needle_b } else { needle_a };
    let percent = row
        .percent
        .map_or_else(|| "\u{2014}".to_string(), |p| format!("{p}%"));
    let key = row.agent.to_lowercase();
    let tooltip_text = pair_state::pair_tooltip_text(row);
    div()
        .id(format!("pair-context-{}", row.agent))
        .on_prepaint(probe_hook(probe, format!("cell-context-{key}-row")))
        .tooltip(move |_: &mut Window, cx: &mut App| {
            let text = tooltip_text.clone();
            cx.new(|_| StripTooltip { text }).into()
        })
        .tooltip_show_delay(Duration::from_millis(500))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .w_full()
        .h(px(34.))
        .min_w_0()
        .child(
            div()
                .on_prepaint(probe_hook(probe, format!("cell-context-{key}-letter")))
                .whitespace_nowrap()
                .flex_shrink_0()
                .w(px(34.))
                .font_family(theme::DOSSIS_FAMILY)
                .font_weight(FontWeight::BOLD)
                .text_size(px(28.))
                .line_height(px(34.))
                .text_color(letter_color)
                .child(format!("{} ", row.agent)),
        )
        .child(pair_context_bar(row.parts, &key, probe))
        .child(
            div()
                .on_prepaint(probe_hook(probe, format!("cell-context-{key}-pct")))
                .whitespace_nowrap()
                .flex_shrink_0()
                .w(px(percent_w))
                .text_right()
                .font_family(theme::DOSSIS_FAMILY)
                .font_weight(FontWeight::BOLD)
                .text_size(px(28.))
                .line_height(px(34.))
                .text_color(theme::dock_cell_context_color())
                .child(percent),
        )
}

/// One agent's context bar in the two-agent wide dock's CONTEXT cell — the
/// one-agent parts bar (same colours, compaction mark) on the agent's own
/// parts, or the empty track with no data, 26 px tall with the limit mark
/// as tall as the bar. `key` is the agent's lower-case letter; the bar is
/// probed as `cell-context-{key}-bar`.
fn pair_context_bar(
    parts: Option<ContextParts>,
    key: &str,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    let track = |inner: Div| {
        div()
            .on_prepaint(probe_hook(probe, format!("cell-context-{key}-bar")))
            .flex_1()
            .min_w_0()
            .h(px(26.))
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .child(inner)
    };
    match parts {
        Some(parts) => {
            let mut bar = div()
                .w_full()
                .h(px(26.))
                .rounded(px(3.))
                .bg(theme::dock_bar_track())
                .overflow_hidden()
                .flex()
                .flex_row();
            for (k, _name, _explanation, color, tokens) in strip_kinds(&parts) {
                if tokens == 0 {
                    continue;
                }
                let share = (tokens as f64 / parts.window as f64).clamp(0.0, 1.0) as f32;
                bar = bar.child(
                    div()
                        .on_prepaint(probe_hook(
                            probe,
                            format!("cell-context-{key}-part-{k}"),
                        ))
                        .w(relative(share))
                        .h(px(26.))
                        .flex_shrink_0()
                        .bg(color),
                );
            }
            let mark_at = (parts.compact_at as f64 / parts.window as f64).clamp(0.0, 1.0) as f32;
            track(bar).child(
                div()
                    .on_prepaint(probe_hook(probe, format!("cell-context-{key}-mark")))
                    .absolute()
                    .left(relative(mark_at))
                    .w(px(2.))
                    .h(px(26.))
                    .bg(theme::nn_amber()),
            )
        }
        None => track(
            div()
                .w_full()
                .h(px(26.))
                .rounded(px(3.))
                .bg(theme::dock_bar_track()),
        ),
    }
}

/// One agent's block in the two-agent wide dock's NOW column: two lines —
/// line 1, the letter 34 px bold in its needle colour at the left and the
/// agent's average 44 px bold at the right; line 2, the word of what it
/// does 18 px at the left (amber for "asks you", muted for "waits" and
/// "done") and its time 18 px at the right. The block carries the agent's
/// tooltip.
fn pair_now_agent_block(
    row: &pair_state::PairAgentRow,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> impl IntoElement {
    let (needle_a, needle_b) = theme::pair_needle_colors();
    let letter_color = if row.agent == "B" { needle_b } else { needle_a };
    let word_color = match row.now_word {
        "asks you" => theme::nn_amber(),
        // "waits" between two steps, "done" after the turn ended —
        // both muted.
        "waits" | "done" => theme::dock_cell_muted(),
        _ => theme::gauge_text(),
    };
    let elapsed = pair_state::format_duration(row.now_elapsed);
    let avg = row
        .avg
        .map_or_else(|| "\u{2014}".to_string(), |a| a.to_string());
    let tooltip_text = pair_state::pair_tooltip_text(row);
    let key = row.agent.to_lowercase();
    div()
        .id(format!("pair-now-{}", row.agent))
        .on_prepaint(probe_hook(probe, format!("cell-speed-now-{key}-block")))
        .tooltip(move |_: &mut Window, cx: &mut App| {
            let text = tooltip_text.clone();
            cx.new(|_| StripTooltip { text }).into()
        })
        .tooltip_show_delay(Duration::from_millis(500))
        .flex()
        .flex_col()
        .gap(px(2.))
        .w_full()
        .min_w_0()
        // Line 1: the letter at the left, the average at the right.
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .w_full()
                .h(px(52.))
                .min_w_0()
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, format!("cell-speed-now-{key}-letter")))
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(34.))
                        .line_height(px(52.))
                        .text_color(letter_color)
                        .child(format!("{} ", row.agent)),
                )
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, format!("cell-speed-now-{key}-avg")))
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(44.))
                        .line_height(px(52.))
                        .text_color(theme::gauge_text())
                        .child(avg),
                ),
        )
        // Line 2: the word at the left, its time at the right. The two
        // longest texts — "asks you" (86.4 px) and "59m 59s" (75.6 px) —
        // leave only 4 px in the 166 px column, so the gap stays at 2 px.
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(2.))
                .w_full()
                .h(px(22.))
                .min_w_0()
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, format!("cell-speed-now-{key}-word")))
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(18.))
                        .line_height(px(22.))
                        .text_color(word_color)
                        .child(row.now_word),
                )
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, format!("cell-speed-now-{key}-time")))
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(18.))
                        .line_height(px(22.))
                        .text_color(theme::dock_cell_muted())
                        .child(elapsed),
                ),
        )
}

/// The pair's task line under the thin line: "tasks joined" 18 px and its
/// value 18 px ("12/12" at the most). While the plan is not ready: a dash.
///
/// The 2026-12-30 task: while a join runs the line reads "joining" — the
/// amber of "asks you" — and the time since that join started, muted, at
/// the left; the joined count stays at the right. The build task: while a
/// build runs and no join does, the same line reads "building" with the
/// build's time, at the same colors and sizes; a join running at the same
/// time wins. `None` in both keeps "tasks joined". The sizes, the 22 px
/// height and the value never change.
///
/// The two longest texts sum to 183.6 px — over the 166 px column: the
/// row has no gap left to give (the numbers are 18 px and never shrink),
/// so the value runs past the column into the cell's 18 px right padding
/// and ends at the cell's edge.
fn pair_task_row(
    tasks: Option<(usize, Option<usize>, usize)>,
    // The 2026-12-30 task: the running join's time; `None` between two
    // joins and after the turn's end — the line keeps "tasks joined".
    joining: Option<Duration>,
    // The build task: the running build's time — `None` between two
    // builds and after the turn's end; a join wins over it when both run.
    building: Option<Duration>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    let value = match tasks {
        Some((filled, _current, total)) => format!("{filled}/{total}"),
        None => "\u{2014}".to_string(),
    };
    // The left text: "tasks joined" muted, or — while a join runs —
    // "joining" in the amber of "asks you" and the join's time muted
    // after it, on one line at the same sizes; while a build runs and no
    // join does, the same line with "building" and the build's time.
    let label = match (joining, building) {
        (Some(joining), _) => {
            let time = pair_state::format_duration(joining);
            div()
                .on_prepaint(probe_hook(probe, "cell-speed-tasks-label".into()))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .min_w_0()
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, "cell-speed-tasks-joining".into()))
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(18.))
                        .line_height(px(22.))
                        .text_color(theme::nn_amber())
                        .child("joining"),
                )
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, "cell-speed-tasks-join-time".into()))
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(18.))
                        .line_height(px(22.))
                        .text_color(theme::dock_cell_muted())
                        .child(time),
                )
        }
        (None, Some(building)) => {
            let time = pair_state::format_duration(building);
            div()
                .on_prepaint(probe_hook(probe, "cell-speed-tasks-label".into()))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .min_w_0()
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, "cell-speed-tasks-building".into()))
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(18.))
                        .line_height(px(22.))
                        .text_color(theme::nn_amber())
                        .child("building"),
                )
                .child(
                    div()
                        .on_prepaint(probe_hook(probe, "cell-speed-tasks-build-time".into()))
                        .whitespace_nowrap()
                        .flex_shrink_0()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(18.))
                        .line_height(px(22.))
                        .text_color(theme::dock_cell_muted())
                        .child(time),
                )
        }
        (None, None) => div()
            .on_prepaint(probe_hook(probe, "cell-speed-tasks-label".into()))
            .whitespace_nowrap()
            .flex_shrink_0()
            .font_family(theme::DOSSIS_FAMILY)
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(18.))
            .line_height(px(22.))
            .text_color(theme::dock_cell_muted())
            .child("tasks joined"),
    };
    div()
        .on_prepaint(probe_hook(probe, "cell-speed-tasks-row".into()))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .h(px(22.))
        .min_w_0()
        .child(label)
        .child(
            div()
                .on_prepaint(probe_hook(probe, "cell-speed-tasks-value".into()))
                .whitespace_nowrap()
                .flex_shrink_0()
                .font_family(theme::DOSSIS_FAMILY)
                .font_weight(FontWeight::BOLD)
                .text_size(px(18.))
                .line_height(px(22.))
                .text_color(theme::gauge_text())
                .child(value),
        )
}

/// The two-agent wide dock's NOW column content: one block per agent, a thin
/// line, then the task line. The 4 px gaps keep the content inside the 214
/// px row: the title (22), the two blocks (76 each), the line (1) and the
/// task line (22) sum to 213 px with the gaps.
fn pair_now_column(
    rows: &[pair_state::PairAgentRow],
    tasks: Option<(usize, Option<usize>, usize)>,
    // The 2026-12-30 task: the running join's time — `Some` while a join
    // runs, the task line reading "joining" and the time.
    joining: Option<Duration>,
    // The build task: the running build's time — `Some` while a build
    // runs and no join does, the task line reading "building" and the
    // time.
    building: Option<Duration>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    let mut column = div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .w_full()
        .min_w_0();
    for row in rows {
        column = column.child(pair_now_agent_block(row, probe));
    }
    column
        .child(div().w_full().h(px(1.)).bg(theme::dock_cell_sep()))
        .child(pair_task_row(tasks, joining, building, probe))
}

/// The 2026-12-26 design task: the wide dock's SPEED cell — a row, centred
/// vertically, 420 px wide with the dock's 18 px of padding at both sides:
/// the 200 px gauge at the left, an 18 px gap and the column with the rest
/// (166 px). The column is 180 px tall, centred in the 216 px dock, with
/// its three blocks spread by `justify_between` and no gap:
/// 1. the label SPEED — 24 px tall, centred in the column, Dosis bold
///    20 px in the cell's colour;
/// 2. two rows of 40 px, one under the other with no gap — avg, then
///    cache. Each row has two halves of 82 px: the name centred in the
///    left half (Dosis medium 20 px, `dock_cell_muted`), the value centred
///    in the right half (Dosis bold 34 px, `gauge_text`); nothing is
///    aligned to the right. The middle of the small letters of the name
///    and the middle of the digits stand on the row's centre line (y=20):
///    the name's baseline at y=24.5 and the value's at y=32 from the row's
///    top, placed with [`crate::gauge::text_baseline`], as gauge.rs places
///    the rate — not with items_center. The avg mark is a canvas triangle
///    (gauge.rs's way, `PathBuilder::fill()`), pointing down, 10 x 8 px in
///    the gauge's amber, centred on y=20 of its row, in an absolute
///    element whose right edge is 6 px before the word's left edge — it
///    never moves the word off centre;
/// 3. the caption "last 30 steps" (14 px, line height 18, centred in the
///    column), 4 px and the chart ([`strip_columns_chart`]) at 38 px, as
///    wide as the column.
///
/// The dock task: during a two-agent turn (`pair` carries the open
/// agents' values) the column is the full row's height and shows, instead
/// of the chart, the "avg tok/s" title (18 px, once) and the NOW column —
/// one block per agent (the letter 34 px bold and the average 44 px bold
/// on line 1, the word and its time 18 px on line 2), the thin line and
/// the "tasks joined" line (18 px). The phase time at the bottom left is
/// not drawn while two agents are open — each agent shows its own time;
/// the lamp stays.
///
/// The row is tall enough for the 200 px gauge — the gauge is the tallest
/// item, so the row is never under it. The narrow dock keeps the three-row
/// cell instead.
#[allow(clippy::too_many_arguments)]
fn speed_gauge_row(
    needle_rate: f32,
    // The dock task: the second needle's spring `x` during a two-agent
    // turn; `None` draws today's single needle.
    needle_b_x: Option<f32>,
    number: Option<u32>,
    tremble_amp: f32,
    needle_t: f32,
    avg: Option<u32>,
    cache: Option<u8>,
    tokens_written: u64,
    step_rates: &[u32],
    // The dock task: during a two-agent turn the agents' NOW rows and the
    // task line, the 2026-12-30 task the running join's time, and the
    // build task the running build's time — `Some((rows, tasks, joining,
    // building))`; `None` keeps today's avg/cache rows and the chart.
    pair: Option<(
        &[pair_state::PairAgentRow],
        Option<(usize, Option<usize>, usize)>,
        Option<Duration>,
        Option<Duration>,
    )>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    window: &Window,
    // The 2026-12-26 task: the lamp in the corner beside the dial — the
    // element already carries its own tooltip; and the time in the
    // current phase ("8s", "3m"), bottom left, only while a turn runs.
    pulse_lamp: AnyElement,
    pulse_time: Option<String>,
    // The 2026-12-26 task: the lamp's label ([`pulse::lamp_label`]) and,
    // with it, the sentence of the lamp's tooltip — the block of the last
    // 30 steps and its bars gives their place to the sentence. `None` for
    // both keeps today's time and bars.
    label: Option<&'static str>,
    sentence: Option<String>,
    // The 2026-12-26 task: whether the gauge draws the needle layers —
    // the needle, the rate number and the hub cap. `false` when the
    // needle rides its own view, the sibling of this window's chat: the
    // sibling paints those layers after this row; the gauge keeps the
    // face, the average mark and the odometer.
    needle_layers: bool,
) -> Div {
    // The 2026-12-26 task: the drawn value — `x` plus the tremble, added
    // only when drawing, never to `x`. The dock task: the second needle's
    // drawn value rides with it during a two-agent turn.
    let drawn = needle_rate + crate::gauge::tremble(needle_t, tremble_amp);
    let drawn_b = needle_b_x.map(|x| x + crate::gauge::tremble(needle_t, tremble_amp));
    // The gauge at the left of the row; it never shrinks.
    let gauge_el =
        crate::gauge::gauge(drawn, drawn_b, number, avg, tokens_written, window, probe, needle_layers)
            .flex_shrink_0();

    // The rows' fonts and their baseline offsets, from the window's own
    // text system — the same one the cell rendered with. The line height
    // only sets the box; the top is placed so the baseline lands on its
    // target (y=24.5 for the name, y=32 for the value) whatever the line
    // height, as gauge.rs places the rate — with
    // [`crate::gauge::text_baseline`], which takes the descent's absolute
    // value.
    let ts = window.text_system();
    let mut name_font = font(theme::DOSSIS_FAMILY);
    name_font.weight = FontWeight::MEDIUM;
    let name_font_id = ts.resolve_font(&name_font);
    let name_lh = px(40.);
    let name_baseline = crate::gauge::text_baseline(
        f32::from(ts.ascent(name_font_id, px(20.))),
        f32::from(ts.descent(name_font_id, px(20.))),
        f32::from(name_lh),
    );
    let name_top = px(24.5 - name_baseline);
    let mut value_font = font(theme::DOSSIS_FAMILY);
    value_font.weight = FontWeight::BOLD;
    let value_font_id = ts.resolve_font(&value_font);
    let value_lh = px(40.);
    let value_baseline = crate::gauge::text_baseline(
        f32::from(ts.ascent(value_font_id, px(34.))),
        f32::from(ts.descent(value_font_id, px(34.))),
        f32::from(value_lh),
    );
    let value_top = px(32.0 - value_baseline);

    // The width of the word "avg": the mark hangs 6 px before its left
    // edge, and the word stands centred in the 82 px left half, so the
    // mark's left edge is at (82 - word) / 2 - 6 - 10 of the half.
    let mut avg_word_w = 0.;
    for ch in "avg".chars() {
        avg_word_w += ts
            .advance(name_font_id, px(20.), ch)
            .map_or(0., |adv| f32::from(adv.width));
    }
    let mark_left = px((82. - avg_word_w) / 2. - 16.);

    // The avg mark: a small canvas drawing the down-pointing triangle
    // (10 px wide, 8 px tall) in the gauge's amber — gauge.rs's way,
    // `PathBuilder::fill()` and `window.paint_path`, not the ▼ character.
    // Centred on y=20 of its row: the row is 40 px, so the top is at 16.
    let avg_mark = canvas(
        move |_, _, _| {},
        move |bounds, _state, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let mut builder = PathBuilder::fill();
            for (i, (x, y)) in [(0., 0.), (10., 0.), (5., 8.)]
                .into_iter()
                .enumerate()
            {
                let wp = point(px(ox + x), px(oy + y));
                if i == 0 {
                    builder.move_to(wp);
                } else {
                    builder.line_to(wp);
                }
            }
            builder.close();
            if let Ok(path) = builder.build() {
                window.paint_path(path, theme::gauge_avg_mark());
            }
        },
    )
    .absolute()
    .top(px(16.))
    .left(mark_left)
    .w(px(10.))
    .h(px(8.));

    // A missing average or cache share reads a dash.
    let avg_value = avg.map_or_else(|| "—".to_string(), |a| a.to_string());
    let cache_value = cache.map_or_else(|| "—".to_string(), |c| format!("{c}%"));

    // The column that takes the rest of the row. One agent: 180 px tall,
    // centred in the dock's row, its three blocks spread by `justify_between`,
    // no gap. Two agents: the full row's height, its content centred with
    // 4 px gaps — the "avg tok/s" title and the NOW column sum to 209 px
    // inside the 214 px row.
    let column = div()
        .on_prepaint(probe_hook(probe, "cell-speed-col".into()))
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .when(pair.is_none(), |this| this.h(px(180.)).justify_between())
        .when(pair.is_some(), |this| this.h_full().justify_center().gap(px(4.)))
        // Block 1: the label — SPEED one agent, 24 px tall, Dosis bold
        // 20 px; "avg tok/s" a two-agent turn, 22 px tall, bold 18 px —
        // both centred in the column, in the cell's colour.
        .child(
            div()
                .on_prepaint(probe_hook(probe, "cell-speed-title".into()))
                .w_full()
                .h(if pair.is_some() { px(22.) } else { px(24.) })
                .flex()
                .items_center()
                .justify_center()
                .whitespace_nowrap()
                .font_family(theme::DOSSIS_FAMILY)
                .font_weight(FontWeight::BOLD)
                .text_size(if pair.is_some() { px(18.) } else { px(20.) })
                .text_color(theme::dock_cell_speed_color())
                .child(if pair.is_some() { "avg tok/s" } else { "SPEED" }),
        )
        // Block 2: one agent — the two rows of 40 px. Two agents — the NOW
        // column: one block per agent, the thin line, the task line.
        .child(
            div()
                .flex()
                .flex_col()
                .when(pair.is_none(), |this| {
                    this.child(speed_detail_row(
                        "avg",
                        "avg",
                        name_top,
                        avg_value,
                        value_top,
                        Some(avg_mark.into_any_element()),
                        probe,
                    ))
                    .child(speed_detail_row(
                        "cache",
                        "cache",
                        name_top,
                        cache_value,
                        value_top,
                        None,
                        probe,
                    ))
                })
                .when_some(pair, |this, (rows, tasks, joining, building)| {
                    this.child(pair_now_column(rows, tasks, joining, building, probe))
                }),
        )
        // Block 3: the caption "last 30 steps" — 14 px, line height 18,
        // centred in the column — 4 px, then the chart at 38 px, as wide
        // as the column. The 2026-12-26 task: with a label, the caption
        // and the chart give their place to the sentence of the lamp's
        // tooltip — 14 px, centred. The 2026-12-30 task: the sentence the
        // caller carries takes one line only, cut with a "…" tail before
        // it comes here. The block keeps the 60 px the caption and the
        // chart filled (18 + 4 + 38), so nothing else moves. The dock task:
        // during a two-agent turn the block gives its space to the rows
        // above.
        .when(pair.is_none(), |this| {
            this.child(
                div()
                    .flex()
                    .flex_col()
                    .when(label.is_none(), |this| {
                    this.child(
                        div()
                            .on_prepaint(probe_hook(probe, "cell-speed-caption".into()))
                            .w_full()
                            .flex()
                            .justify_center()
                            .whitespace_nowrap()
                            .text_size(px(14.))
                            .line_height(px(18.))
                            // The 2026-12-26 task: the caption lost its colour —
                            // it takes the dock's muted cell colour again.
                            .text_color(theme::dock_cell_muted())
                            .child("last 30 steps"),
                    )
                    .child(div().h(px(4.)))
                    // The wrapper keeps the chart's place probed as
                    // `cell-speed-bar`, the chart area the layout tests measure
                    // the 30 slots against.
                    .child(
                        div()
                            .on_prepaint(probe_hook(probe, "cell-speed-bar".into()))
                            .w_full()
                            .child(strip_columns_chart(
                                step_rates,
                                "speed",
                                px(38.),
                                Some(px(1.5)),
                                probe,
                            )),
                    )
                })
                .when_some(sentence, |this, text| {
                    this.child(
                        div()
                            .on_prepaint(probe_hook(probe, "cell-speed-sentence".into()))
                            .w_full()
                            .h(px(60.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(
                                div()
                                    // The 2026-12-30 task: the text's own box,
                                    // probed — the layout tests read its height
                                    // to tell the one-line sentence from more.
                                    .on_prepaint(probe_hook(
                                        probe,
                                        "cell-speed-sentence-text".into(),
                                    ))
                                    .text_size(px(14.))
                                    .line_height(px(18.))
                                    .text_center()
                                    .line_clamp(3)
                                    .text_color(speed_sentence_red())
                                    .child(text),
                            ),
                    )
                }),
            )
        });

    // The 2026-12-26 task: with a label, the label takes the phase time's
    // place at the bottom left corner; without one, the time stands as
    // today — only while a turn runs. Both hang absolute: they never take
    // part in the layout.
    let mut cell = div()
        .on_prepaint(probe_hook(probe, "cell-speed".into()))
        .w(px(420.))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        // The 2026-12-26 task: the lamp and the phase time hang absolute
        // in the cell's corners — they never take part in the layout, so
        // they never touch the dial.
        .relative()
        .bg(linear_gradient(
            180.,
            linear_color_stop(theme::dock_cell_speed_tint(), 0.),
            linear_color_stop(theme::dock_bg_bottom(), 1.),
        ))
        .px(theme::DOCK_CELL_PADDING)
        .child(gauge_el)
        .child(div().w(px(18.)).flex_shrink_0())
        .child(column)
        // The lamp: 8 px from the left and the top, in the empty corner
        // beside the dial.
        .child(
            div()
                .on_prepaint(probe_hook(probe, "cell-speed-lamp".into()))
                .absolute()
                .left(px(8.))
                .top(px(8.))
                .child(pulse_lamp),
        );
    match label {
        Some(text) => cell = cell.child(speed_label_element(text, window, probe)),
        None => {
            // The time in the current phase: bottom left corner, 14 px,
            // muted — only while a turn runs. The wide-dock task: while
            // two agents are open it is not drawn — each agent's line 2
            // already shows its own time. The lamp stays.
            cell = cell.when(pair.is_none(), |cell| {
                cell.when_some(pulse_time, |cell, text| {
                    cell.child(
                        div()
                            .on_prepaint(probe_hook(probe, "cell-speed-time".into()))
                            .absolute()
                            .left(px(14.))
                            .bottom(px(14.))
                            .whitespace_nowrap()
                            .text_size(px(14.))
                            .line_height(px(18.))
                            .text_color(theme::dock_cell_muted())
                            .child(text),
                    )
                })
            });
        }
    }
    cell
}

/// The 2026-12-26 task: the lamp's label in the wide dock's bottom left
/// corner — the phase time's place, bold, 12 px, the gauge's needle red.
/// It must not touch the dial — the circle inscribed in the gauge's box —
/// so the size shrinks, one px at a time, from 12 down to 10 until the
/// label's box clears the circle; 10 px is the floor, never below.
///
/// The dial's geometry, in cell coordinates: the gauge stands at the row's
/// left, past the cell's 18 px of padding, 200 px tall and centred in the
/// row, so its box spans x 18–218 and the circle's centre sits at
/// (118, cell height / 2) — the dock's design height, 216 px, gives
/// (118, 108). The label's box hangs 14 px from the left and the bottom,
/// and the clearance compares the box's closest point to the centre with
/// the radius, the way the layout tests do.
fn speed_label_element(
    text: &str,
    window: &Window,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    let ts = window.text_system();
    let mut font = font(theme::DOSSIS_FAMILY);
    font.weight = FontWeight::BOLD;
    let font_id = ts.resolve_font(&font);
    let centre_x: f32 = 118.0;
    let centre_y: f32 = 108.0;
    let radius: f32 = 100.0;
    let cell_h: f32 = 216.0;
    let left: f32 = 14.0;
    let bottom: f32 = 14.0;
    // The size: 12 while the label's box clears the circle, one px less
    // while it does not, never below 10.
    let mut size: f32 = 12.0;
    loop {
        let width: f32 = text
            .chars()
            .map(|ch| {
                ts.advance(font_id, px(size), ch)
                    .map_or(0., |adv| f32::from(adv.width))
            })
            .sum();
        let height: f32 = size + 3.0;
        let top: f32 = cell_h - bottom - height;
        let near_x = centre_x.clamp(left, left + width);
        let near_y = centre_y.clamp(top, cell_h - bottom);
        let dist = ((centre_x - near_x).powi(2) + (centre_y - near_y).powi(2)).sqrt();
        if dist >= radius || size <= 10.0 {
            break;
        }
        size -= 1.0;
    }
    div()
        .on_prepaint(probe_hook(probe, "cell-speed-label".into()))
        .absolute()
        .left(px(left))
        .bottom(px(bottom))
        .whitespace_nowrap()
        .text_size(px(size))
        .line_height(px(size + 3.0))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::gauge_needle())
        .child(text.to_string())
}

/// The 2026-12-26 task: the sentence's red — the gauge's needle red,
/// lightened (same hue and saturation, higher lightness) until its
/// contrast with the cell's dark bottom — where the block stands — reads
/// at 4.5 to 1 or above. The needle red alone falls just under the floor
/// on `#020609`; one or two steps of lightness clear it.
fn speed_sentence_red() -> Hsla {
    let background = theme::dock_bg_bottom();
    let mut colour = theme::gauge_needle();
    while hsl_contrast(colour, background) < 4.5 && colour.l < 1.0 {
        colour.l = (colour.l + 0.02).min(1.0);
    }
    colour
}

/// The 2026-12-30 task: the lamp's sentence in the wide dock's SPEED cell
/// stands one line only — the whole text when it fits `room` pixels at the
/// sentence's 14 px, and its longest prefix with a "…" tail when it does
/// not. The window's text system shapes the widths, the same one the cell
/// renders with. The tooltip keeps the whole sentence; this cuts the one
/// the cell carries.
fn one_line_sentence(text: &str, room: f32, window: &Window) -> String {
    let ts = window.text_system();
    let style = window.text_style();
    let width = |s: &str| {
        f32::from(
            ts.layout_line(
                s,
                px(14.),
                &[TextRun {
                    len: s.len(),
                    font: style.font(),
                    color: Hsla::transparent_black(),
                    ..Default::default()
                }],
                None,
            )
            .width,
        )
    };
    if width(text) <= room {
        return text.to_string();
    }
    let ellipsis_w = width("…");
    let mut out = String::new();
    for ch in text.chars() {
        if width(&format!("{out}{ch}")) + ellipsis_w > room {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

/// The WCAG contrast ratio of two colours, on the sRGB relative luminance
/// — the same computation the theme's contrast tests run, duplicated here
/// because the task names the files this one lives in. The hue is gpui's:
/// a fraction of the circle, 0 to 1.
fn hsl_contrast(a: Hsla, b: Hsla) -> f32 {
    let lum = |c: Hsla| {
        let (r, g, bl) = hsl_to_rgb(c.h, c.s, c.l);
        let lin = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(bl)
    };
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// HSL to sRGB channels in 0..=1 — the same conversion theme.rs's tests
/// use: the hue is gpui's fraction of the circle, 0 to 1.
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    if s == 0.0 {
        return (l, l, l);
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let channel = |t: f32| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 1.0 / 2.0 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    (
        channel(h + 1.0 / 3.0),
        channel(h),
        channel(h - 1.0 / 3.0),
    )
}

/// One of the two 40 px rows of the wide dock's SPEED column: the name
/// centred in the 82 px left half, the value centred in the 82 px right
/// half — nothing aligned to the right. The tops come pre-computed from
/// [`crate::gauge::text_baseline`] (the target baseline minus the font's
/// baseline offset), so the baselines land on y=24.5 (name) and y=32
/// (value) whatever the font metrics. The mark, when there is one, hangs
/// in an absolute element — it never takes part in the layout, so the word
/// stays centred.
#[allow(clippy::too_many_arguments)]
fn speed_detail_row(
    key: &str,
    name: &str,
    name_top: Pixels,
    value: String,
    value_top: Pixels,
    mark: Option<AnyElement>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    div()
        .on_prepaint(probe_hook(probe, format!("cell-speed-{key}-row")))
        .w_full()
        .h(px(40.))
        .relative()
        .flex()
        .flex_row()
        .justify_center()
        .child(
            // The left half: the name, centred; the mark, when there is
            // one, absolute before the word.
            div()
                .w(px(82.))
                .h(px(40.))
                .relative()
                .when_some(mark, |this, mark| this.child(mark))
                .child(
                    div()
                        .on_prepaint(probe_hook(
                            probe,
                            format!("cell-speed-{key}-name"),
                        ))
                        .absolute()
                        .left(px(0.))
                        .top(name_top)
                        .w_full()
                        .h(px(40.))
                        .text_center()
                        .whitespace_nowrap()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(20.))
                        .line_height(px(40.))
                        .text_color(theme::dock_cell_muted())
                        .child(name.to_string()),
                ),
        )
        .child(
            // The right half: the value, centred.
            div()
                .w(px(82.))
                .h(px(40.))
                .relative()
                .child(
                    div()
                        .on_prepaint(probe_hook(
                            probe,
                            format!("cell-speed-{key}-value"),
                        ))
                        .absolute()
                        .left(px(0.))
                        .top(value_top)
                        .w_full()
                        .h(px(40.))
                        .text_center()
                        .whitespace_nowrap()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(34.))
                        .line_height(px(40.))
                        .text_color(theme::gauge_text())
                        .child(value),
                ),
        )
}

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
fn context_detail_block(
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

/// Window task: the title bar's time and step data — the old TIME cell's
/// values moved out of the bottom dock, plus the step counter.
pub(crate) struct TitleTask {
    /// The step counter: the todo list's count, or the running turn's
    /// "STEP n/m" line; `None` when neither exists.
    pub counter: Option<state::StepCount>,
    /// The counter's item text, with the "STEP n/m" prefix removed.
    pub item_text: Option<String>,
    /// The time's main value: the elapsed label running, the worked time
    /// idle, or "WAITING FOR YOU" / "COMPACTING" in amber.
    pub time_value: String,
    /// The time's detail: the estimate running, "finished 14:24" idle.
    pub time_detail: String,
    /// The value's colour: amber when waiting or compacting, else the ink.
    pub time_color: Hsla,
    /// The background jobs ("2 jobs running") while there are any.
    pub jobs_text: Option<String>,
    /// The fighting-game sign of how the last turn ended: the asset's file
    /// name and the sign's width in px at 26 px of height — the sign is
    /// scaled up to fill the title bar, keeping this aspect. `Some` only
    /// when the turn is not running, not waiting and not compacting, from
    /// the active row's `last_end` — the same field the sidebar's
    /// `end_mark` reads.
    pub end_sign: Option<(&'static str, f32)>,
}

/// The running turn's "STEP <n>/<m>" counter, from the first line of an
/// assistant text: 1 <= n <= m <= 20. `None` when the line does not carry
/// one.
fn step_line_counter(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("STEP")?.trim_start();
    let digits_end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if digits_end == 0 {
        return None;
    }
    let n: usize = rest[..digits_end].parse().ok()?;
    let after = &rest[digits_end..];
    let after_slash = after.strip_prefix('/')?;
    let total_end = after_slash
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after_slash.len());
    if total_end == 0 {
        return None;
    }
    let m: usize = after_slash[..total_end].parse().ok()?;
    if !(1..=20).contains(&n) || !(1..=20).contains(&m) || n > m {
        return None;
    }
    Some((n, m))
}

impl ChatView {

    /// Window task: the title bar's time and step data. `None` when the
    /// session has no messages. The step counter is the todo list's
    /// `step_count` when there is one; otherwise, while the turn runs, the
    /// last assistant text after the last user message whose first line
    /// starts with "STEP <n>/<m>" (1 <= n <= m <= 20) — the same progress
    /// (n - 0.5) / m feeds the time estimate. The model step number is
    /// gone; the background jobs count stays while it is above 0.
    pub(crate) fn title_task(&mut self) -> Option<TitleTask> {
        if self.active_items().is_empty() {
            return None;
        }
        let (running, waiting, compacting, jobs, todo_count, step_line) = {
            let chat = self.active_chat();
            let todo_count = chat.and_then(|chat| {
                let todos = chat.state.todos.as_deref()?;
                step_count(todos, chat.state.todos_stale)
            });
            let step_line = if todo_count.is_none()
                && chat.is_some_and(|chat| chat.running)
            {
                chat.and_then(|chat| {
                    let items = &chat.state.items;
                    let last_user =
                        items.iter().rposition(|item| item.kind == ItemKind::User)?;
                    items[last_user + 1..]
                        .iter()
                        .rev()
                        .filter(|item| item.kind == ItemKind::AssistantText)
                        .find_map(|item| {
                            let line = item.text.lines().next()?;
                            step_line_counter(line).map(|(n, m)| (n, m, line.to_string()))
                        })
                })
            } else {
                None
            };
            (
                chat.is_some_and(|chat| chat.running),
                chat.is_some_and(|chat| chat.state.waiting_for_approval()),
                chat.is_some_and(|chat| matches!(chat.state.status, Status::Compacting)),
                chat.map(|chat| chat.state.running_jobs).unwrap_or(0),
                todo_count,
                step_line,
            )
        };
        // ASK task (Juan 2026-12-23): the session on screen waits for an
        // answer when the last assistant text after the last user message
        // ends with an ASK block and no turn runs.
        let ask_waiting = self.active_chat().is_some_and(|chat| {
            if chat.running {
                return false;
            }
            let items = &chat.state.items;
            let Some(last_user) = items
                .iter()
                .rposition(|item| item.kind == ItemKind::User)
            else {
                return false;
            };
            let Some(last_assistant) = items[last_user + 1..]
                .iter()
                .rev()
                .find(|item| item.kind == ItemKind::AssistantText)
            else {
                return false;
            };
            ask::split_ask(&last_assistant.text).is_some()
        });
        let counter = match todo_count {
            Some(count) => Some(count),
            None => step_line.map(|(n, m, line)| state::StepCount {
                word: "STEP",
                completed: n - 1,
                total: m,
                current: n,
                current_content: Some(line),
                progress: (n as f64 - 0.5) / m as f64,
                half: Some(n - 1),
            }),
        };
        let item_text = counter.as_ref().and_then(|count| {
            count
                .current_content
                .as_deref()
                .map(strip_step_prefix)
        });
        // The estimate carries the same progress as the counter.
        let eta = self.active.clone().and_then(|id| {
            let progress = counter.as_ref().map_or(0.0, |count| count.progress);
            self.session_eta_text_with(&id, progress, counter.is_some())
        });
        let elapsed = if running {
            elapsed_label(self.active_started())
        } else {
            None
        };
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let tz_offset = local_utc_offset_secs();
        let today = local_day_number(now_ms, tz_offset);
        // The end sign: the file name and width of the fighting-game sign
        // for how the last turn ended, from the row's `last_end` — the same
        // field the sidebar's `end_mark` reads. It is `Some` only when the
        // turn is not running, not waiting and not compacting.
        let (worked, finished, end_sign) = self
            .active
            .as_deref()
            .and_then(|id| self.rows.iter().find(|row| row.id == id))
            .map(|row| {
                let worked = (row.turns > 0).then(|| idle_worked_label(row.worked_ms));
                let end = match row.last_end.as_str() {
                    "completed" => Some(("end_finished.svg", 150.4)),
                    "error" => Some(("end_ko.svg", 93.6)),
                    "aborted" | "max-tokens" | "step-limit" | "open" => {
                        Some(("end_stopped.svg", 102.2))
                    }
                    _ => None,
                };
                let end_sign = if running || waiting || compacting || ask_waiting {
                    None
                } else {
                    end
                };
                (worked, Some(clock_label(row.updated, tz_offset, today)), end_sign)
            })
            .unwrap_or((None, None, None));
        let (time_value, time_detail) = if waiting || ask_waiting {
            ("WAITING FOR YOU".to_string(), String::new())
        } else if compacting {
            ("COMPACTING".to_string(), String::new())
        } else if running {
            (
                elapsed.unwrap_or_else(|| "—".to_string()),
                eta.unwrap_or_default(),
            )
        } else {
            (
                worked.unwrap_or_else(|| "—".to_string()),
                match finished {
                    // The sign replaces the word "finished".
                    Some(finished) if end_sign.is_some() => finished,
                    Some(finished) => format!("finished {finished}"),
                    None => String::new(),
                },
            )
        };
        let time_color = if waiting || compacting || ask_waiting {
            theme::nn_amber()
        } else {
            theme::nn_ink()
        };
        let jobs_text = (jobs > 0).then(|| {
            if jobs == 1 {
                "1 job running".to_string()
            } else {
                format!("{jobs} jobs running")
            }
        });
        Some(TitleTask {
            counter,
            item_text,
            time_value,
            time_detail,
            time_color,
            jobs_text,
            end_sign,
        })
    }

    pub(crate) fn status_text(&self) -> String {
        // The strip follows the session on screen (piece 10 step 4b): its
        // status. A background session's status updates its row's dot only.
        // Piece 10 step 6b: the folder leaves the footer — the title bar and
        // the composer card already show it. The empty session keeps the
        // footer's text: it hides the line while the status is idle and
        // shows only the status text while connecting, stopped or in error.
        let status_text = if !self.initialized
            && self
                .active_chat()
                .is_none_or(|chat| chat.state.error.is_none())
        {
            "connecting…".to_string()
        } else if self
            .active_chat()
            .is_some_and(|chat| chat.state.error.is_some())
        {
            "server stopped".to_string()
        } else if self
            .active_chat()
            .is_some_and(|chat| chat.state.waiting_for_approval())
        {
            "waiting for your approval".to_string()
        } else {
            self.active_chat()
                .map(|chat| match chat.state.status {
                    Status::Compacting => "compacting".to_string(),
                    Status::Running => "running".to_string(),
                    Status::Idle => "idle".to_string(),
                })
                .unwrap_or_else(|| "idle".to_string())
        };
        status_text
    }

    /// Status strip task STEP 2/3, correction 1b: the time-estimate text of
    /// ONE session. While that session's turn waits for approval the text
    /// freezes: the wait is not work, so the estimate must not drift while
    /// nobody answers — the last text computed before the wait is the
    /// estimate until the turn runs again. The freeze lives per session
    /// (`SessionChat::eta_frozen`), so the strip reads the active session's
    /// text and every running sidebar row reads its own. `None` when the
    /// rule says show nothing or the session is unknown.
    pub(crate) fn session_eta_text(&mut self, session_id: &str) -> Option<String> {
        let chat = self.sessions.get_mut(session_id)?;
        let waiting = chat.state.waiting_for_approval();
        // The estimate's inputs, read before the borrow ends so the freeze
        // can be written: the turn's elapsed minutes, the STEP 1 progress,
        // whether a task list exists and the running prompt's length.
        let (elapsed_min, progress, has_task_list, prompt_chars) = {
            let elapsed_min = chat
                .started
                .map(|started| started.elapsed().as_secs_f64() / 60.0)
                .unwrap_or(0.0);
            let count = chat
                .state
                .todos
                .as_deref()
                .and_then(|todos| step_count(todos, chat.state.todos_stale));
            let prompt_chars = chat
                .state
                .items
                .iter()
                .rev()
                .find(|item| item.kind == ItemKind::User)
                .map_or(0, |item| item.text.chars().count());
            (
                elapsed_min,
                count.as_ref().map_or(0.0, |count| count.progress),
                count.is_some(),
                prompt_chars,
            )
        };
        if waiting {
            return chat.eta_frozen.clone();
        }
        let text = eta::estimate_text(
            &self.task_minutes,
            elapsed_min,
            progress,
            has_task_list,
            prompt_chars,
        );
        if text.is_some() {
            chat.eta_frozen = text.clone();
        }
        text
    }

    /// Window task: the same estimate as [`Self::session_eta_text`], but
    /// the progress and the task-list flag come from the caller — the title
    /// bar's counter may be a "STEP n/m" line rather than a todo list.
    fn session_eta_text_with(
        &mut self,
        session_id: &str,
        progress: f64,
        has_task_list: bool,
    ) -> Option<String> {
        let chat = self.sessions.get_mut(session_id)?;
        let waiting = chat.state.waiting_for_approval();
        let elapsed_min = chat
            .started
            .map(|started| started.elapsed().as_secs_f64() / 60.0)
            .unwrap_or(0.0);
        let prompt_chars = chat
            .state
            .items
            .iter()
            .rev()
            .find(|item| item.kind == ItemKind::User)
            .map_or(0, |item| item.text.chars().count());
        if waiting {
            return chat.eta_frozen.clone();
        }
        let text = eta::estimate_text(
            &self.task_minutes,
            elapsed_min,
            progress,
            has_task_list,
            prompt_chars,
        );
        if text.is_some() {
            chat.eta_frozen = text.clone();
        }
        text
    }

    /// Status strip task STEP 3: the status strip that replaces the footer
    /// line. It sits directly under the composer rows — the caller adds it
    /// to the bottom dock, edge to edge and down to the window's bottom edge.
    /// New dock step 1/3: the caller receives the two parts apart — the
    /// CONTEXT part (with its detail block) and the SPEED cell — and places
    /// each one: the wide dock puts the CONTEXT part in the left column and
    /// the 400 px SPEED cell at the right, full height; the narrow dock
    /// keeps today's arrangement, the two cells side by side at the bottom.
    /// (The TIME cell moved to the title bar; the TOKENS cell went away in
    /// the 2026-12-24 task and its figures moved into SPEED.) Each cell
    /// carries a small HUD label, a main value, the bar and one detail row;
    /// a missing value is a dash. The empty session, connecting and
    /// server-stopped states keep the footer's text: one muted line. The
    /// probe keeps the footer's keys — "footer" in both maps — so the
    /// layout tests measure the strip where they measured the footer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn status_strip(
        &mut self,
        window: &Window,
        empty_session: bool,
        tokens: &SemanticThemeTokens,
        probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        text_probe: Rc<RefCell<HashMap<String, String>>>,
        // The context detail task: the view's weak handle — the CONTEXT
        // cell's click toggles the detail block through it.
        weak: WeakEntity<ChatView>,
        // New dock step 1/3: whether the dock is narrower than 700 px —
        // the narrow dock keeps today's arrangement of the two parts:
        // CONTEXT at two thirds of the width and SPEED the rest, side by
        // side at the bottom. The wide dock places the parts apart.
        narrow: bool,
        // The 2026-12-26 task: whether motion is on — `App::reduce_motion()`
        // false: no tremble (the needle itself sits on its target then).
        motion: bool,
    ) -> Option<StripParts> {
        let status_text = self.status_text();
        let strip_idle_and_empty = empty_session
            && self.initialized
            && self
                .active_chat()
                .is_none_or(|chat| {
                    chat.state.error.is_none()
                        && !chat.state.waiting_for_approval()
                        && matches!(chat.state.status, Status::Idle)
                });
        // Piece 10 step 6b: an empty idle session hides the line.
        if strip_idle_and_empty {
            return None;
        }

        // The empty session, connecting and server-stopped states keep
        // their text: one muted line, as the footer drew it.
        if empty_session {
            text_probe
                .borrow_mut()
                .insert("footer".into(), status_text.clone());
            return Some(StripParts::Line(
                div()
                    .flex()
                    .flex_row()
                    .w_full()
                    .px_4()
                    .pb_2()
                    .gap_2()
                    .flex_shrink_0()
                    .text_sm()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_color(tokens.colors.muted_foreground)
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("footer".into(), bounds);
                        }
                    })
                    .child(status_text)
                    .into_any_element(),
            ));
        }

        // The session's data for the two cells. Everything the cells read
        // is cloned out here. Window dock task STEP 3: the SPEED cell also
        // draws the session's last 30 step rates (`step_rates`) as a column
        // chart. The 2026-12-24 task: `context_parts` is the engine's count
        // of what fills the context; without it CONTEXT falls back to the
        // single fill.
        let (
            context_tokens,
            context_parts,
            cache_percent,
            tok_per_s,
            avg_tok_per_s,
            tokens_read,
            tokens_written,
            tokens_cached,
            step_rates,
            running,
            context_history,
            context_largest,
        ) = self
            .active_chat()
            .map(|chat| {
                (
                    chat.state.context_tokens,
                    chat.state.context_parts,
                    chat.state.cache_percent,
                    chat.state.tok_per_s,
                    chat.state.avg_tok_per_s(),
                    chat.state.tokens_read,
                    chat.state.tokens_written,
                    chat.state.tokens_cached,
                    chat.state.step_rates.clone(),
                    // The context detail task: the turn's running flag
                    // tells the "Compact now" button what to say, and
                    // the history feeds its chart.
                    chat.running,
                    chat.state.context_history.clone(),
                    chat.state.context_largest.clone(),
                )
            })
            .unwrap_or((
                None,
                None,
                None,
                None,
                None,
                0,
                0,
                0,
                Vec::new(),
                false,
                Vec::new(),
                Vec::new(),
            ));

        // CONTEXT: the context window's use, "69%" over the bar and
        // "90K of 131K"; value and bar amber from 80 %, the bar a cyan →
        // magenta gradient below it (window dock task STEP 3).
        // The window (2026-12-29): the one the session's last
        // `context/parts` event carries; the default until the first one
        // arrives.
        let context_window = context_parts.map_or(CONTEXT_WINDOW, |parts| parts.window);
        let (context_percent, context_amber) =
            match state::context_percent(context_tokens, context_window) {
                Some((percent, amber)) => (Some(percent), amber),
                None => (None, false),
            };
        // Two agents turns: where the context of the session is shown, show
        // the one of each agent of the turn ("A 34% · B 21%"), from
        // [`ChatState::open_agent_context_tokens`] — an agent with no
        // current step reads a dash; with no open step, as today. The dock
        // task: the letters draw in their agents' needle colours
        // ([`pair_join_row`]), the percents in the cell's own colour, font
        // and size — the text is the one the probe carries.
        let agent_context = self
            .active_chat()
            .map(|chat| chat.state.open_agent_context_tokens())
            .unwrap_or_default();
        let (context_value, context_value_el) = if agent_context.is_empty() {
            let text = match context_percent {
                Some(percent) => format!("{percent}%"),
                None => "\u{2014}".to_string(),
            };
            let el = div().child(text.clone());
            (text, el)
        } else {
            let segments: Vec<(String, String)> = agent_context
                .iter()
                .map(|(agent, tokens, window)| {
                    (
                        agent.clone(),
                        match tokens {
                            Some(tokens) => format!(
                                "{}%",
                                state::context_percent(
                                    Some(*tokens),
                                    // The step's own window (2026-12-29) when
                                    // its events carry one, the default else.
                                    window.unwrap_or(CONTEXT_WINDOW)
                                )
                                .map_or(0, |(percent, _)| percent)
                            ),
                            None => "\u{2014}".to_string(),
                        },
                    )
                })
                .collect();
            let text = segments
                .iter()
                .map(|(agent, text)| format!("{agent} {text}"))
                .collect::<Vec<_>>()
                .join(" · ");
            (text, pair_join_row(&segments, None))
        };
        // CONTEXT, dock cells task STEP 2 and the 2026-12-24 task: the
        // muted text right after the label — the tokens over the window and
        // the tokens left until the engine compacts ("46K of 131K · 61K
        // until it compacts"); row 3 is the legend of the parts bar.
        let context_muted = state::context_use(
            context_tokens,
            context_window,
            context_parts.map(|parts| parts.compact_at),
        );
        let context_color = if context_amber {
            theme::nn_amber()
        } else {
            theme::nn_ink()
        };
        // The 2026-12-24 task: with the engine's count, CONTEXT draws the
        // stacked bar of the parts; without it — an old session, or one
        // just summarized — it keeps the single fill at the context use.
        let context_bar = match context_parts {
            Some(parts) => StripBar::Parts(parts),
            None => StripBar::Fill(
                context_percent.map_or(0.0, |percent| percent as f64 / 100.0),
                if context_amber {
                    theme::nn_amber()
                } else {
                    theme::dock_context_bar_from()
                },
                if context_amber {
                    None
                } else {
                    Some((
                        theme::dock_context_bar_from(),
                        theme::dock_context_bar_to(),
                    ))
                },
            ),
        };
        let context_legend = context_parts.map(|parts| strip_legend(&parts, &probe));

        // SPEED, dock cells task STEP 2 and the 2026-12-24 task: the detail
        // in two parts — "avg 180 · cache 97%" at the left edge, the tokens
        // written at the right. The read and cached figures live only in
        // the tooltip.
        let speed_value = match tok_per_s {
            Some(rate) => format!("{rate} tok/s"),
            None => "—".to_string(),
        };
        let (speed_detail_left, speed_detail_right) =
            state::speed_detail(avg_tok_per_s, cache_percent, tokens_written);
        // The SPEED cell's tooltip: the read and the cached total, and a
        // line explaining the odometer — the tokens the model wrote in this
        // session.
        let speed_tooltip = format!(
            "{}\nOdometer: tokens written by the model in this session",
            state::tokens_tooltip(tokens_read, tokens_cached)
        );

        // The whole line, for the text probe: the two main values joined,
        // as the footer joined its parts.
        text_probe.borrow_mut().insert(
            "footer".into(),
            [context_value.clone(), speed_value.clone()].join(" · "),
        );

        // Window dock task STEP 3, dock-polish task STEP 1, dock cells task
        // STEP 2, 2026-12-24 task: the two cells — CONTEXT and SPEED — each
        // with its tint, its HUD label in the cell's colour and its own bar:
        // CONTEXT the stacked bar of the parts (the single fill without a
        // count), SPEED a column chart of the session's last 30 step rates,
        // filled from the right. New dock step 1/3: the parts go to the
        // caller apart — the CONTEXT part (the detail block when open, then
        // the cell) and the SPEED cell — and the dock places each one.
        // The context detail task: the cell's click reaches the view
        // through a weak handle of its own.
        let weak_cell = weak.clone();
        let context_cell = strip_cell(
            "context",
            "CONTEXT",
            None,
            context_muted,
            context_value_el,
            context_color,
            context_bar,
            String::new(),
            String::new(),
            context_legend,
            theme::dock_cell_context_tint(),
            theme::dock_cell_context_color(),
            // New dock step 1/3: the cell fills its part — the part carries
            // the width: two thirds of the narrow row, the whole left
            // column in the wide dock.
            Some(relative(1.)),
            &probe,
            window,
        )
        // The context detail task: a click on the cell opens or closes the
        // detail block above the row of cells; the tooltip only points at
        // it — the parts explanation lives in the block's rows. The `id`
        // wraps the cell in a Stateful, which is where the fluent tooltip
        // and the click live (the sidebar rows do the same). With the
        // detail open the cell has no tooltip — its own rows explain the
        // parts; closed, the tooltip waits one second so a passing mouse
        // does not flash it over the legend.
        .id("strip-context-parts")
        .when(!self.context_detail_open, |this| {
            this.tooltip(move |_: &mut Window, cx: &mut App| {
                let text = "What fills the context. Click for the detail.".to_string();
                cx.new(|_| StripTooltip { text }).into()
            })
            .tooltip_show_delay(Duration::from_secs(1))
        })
        .cursor_pointer()
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            if let Some(view) = weak_cell.upgrade() {
                view.update(cx, |view, cx| {
                    view.context_detail_open = !view.context_detail_open;
                    cx.notify();
                });
            }
        });
        // New dock step 2/3: the narrow dock (under 700 px) keeps today's
        // SPEED cell with its bars; the wide dock draws the gauge row — the
        // gauge at the left, a 16 px gap and a column with the label, the
        // average, the cache share, the "last 30 steps" caption and today's
        // column chart.
        // The 2026-12-26 task: the needle's tremble — added only when
        // drawing: 2.5 while there is a live rate, 0 without one — also
        // while a turn runs; no tremble under `App::reduce_motion()`.
        // The dock task: the two open agents' live rates — during a
        // two-agent turn the second needle rides with the first, and the
        // cells' rows show the agents' values. The wide dock only: the
        // narrow dock has no gauge, as today.
        let pair_rates = if narrow {
            None
        } else {
            self.pair_live_rates(Instant::now())
        };
        let live = match pair_rates {
            Some((a, b)) => a.or(b),
            None => self
                .active_chat()
                .and_then(|chat| chat.state.live_rate(Instant::now())),
        };
        let tremble_amp = if motion {
            crate::gauge::tremble_amplitude(live)
        } else {
            0.0
        };
        let needle_t = self.needle_epoch.elapsed().as_secs_f32();
        // The dock task: the second needle's spring `x` and the open
        // agents' values, `None` outside a two-agent turn.
        let needle_b_x = pair_rates.map(|_| self.needle_b.x);
        // The dock task: the two agents' NOW rows and the task line during a
        // two-agent turn — the clocks and the last-context memory update
        // here, once per frame; `None` outside a two-agent turn. The row
        // gate is [`pair_state::pair_dock_shown`]: the dock stays from the
        // first agent step until the next turn starts — between steps the
        // idle agent reads "waits", after the turn ends each agent keeps
        // its average, its last bar and percent, and reads "done" beside
        // the frozen sum of its write/review/fix times.
        let pair_now = if narrow {
            None
        } else {
            self.active_chat_mut()
                .filter(|chat| pair_state::pair_dock_shown(&chat.state))
                .map(|chat| {
                    let now = Instant::now();
                    let rows = if chat.state.pair_open.is_empty() && !chat.state.turn_running() {
                        // After the end (the memory kept, the clocks
                        // cleared): the frozen "done" rows.
                        pair_state::ended_pair_rows(&chat.state)
                    } else {
                        // A step runs, or the turn sits between two
                        // steps: the live rows, "waits" with none.
                        pair_state::open_pair_rows(&mut chat.state, now)
                    };
                    let tasks = pair_state::pair_task_count(&chat.state);
                    // The 2026-12-30 task: the running join's time — while
                    // a join runs the task line reads "joining" and this
                    // time; `None` keeps "tasks joined". The build task:
                    // the running build's time — while a build runs and no
                    // join does, the task line reads "building" and this
                    // time; a join running at the same time wins.
                    let joining = pair_state::join_elapsed(&chat.state);
                    let building = pair_state::build_elapsed(&chat.state);
                    (rows, tasks, joining, building)
                })
                // No rows: today's rows, not an empty pair.
                .filter(|(rows, _, _, _)| !rows.is_empty())
        };
        // The 2026-12-26 task: the lamp in the SPEED cell — its state comes
        // from the last `session/pulse` answer, its age, the model server's
        // state and the approval wait ([`crate::pulse::lamp_state`]), then
        // Failed on the session's own flag; the glow beats for 600 ms after
        // every answer; the tooltip carries the lamp's sentence. The narrow
        // dock places the lamp beside the SPEED label, the wide dock in the
        // corner beside the dial, with the time in the current phase at the
        // bottom left while a turn runs. The 2026-12-26 task: with a label
        // ([`pulse::lamp_label`]), the label takes the time's place in the
        // wide dock and stands beside the lamp in the narrow one, and the
        // block of the last 30 steps and its bars gives its place to the
        // lamp's sentence.
        let pulse_now = Instant::now();
        let pulse_state = self.pulse_state();
        let (pulse_answer, pulse_age) = self.pulse_answer_age();
        // The 2026-12-26 repair: the beat flag — [`pulse::lamp_glow`] turns
        // the state and this flag into the lamp's glow.
        let pulse_beating = match &self.pulse_answer {
            Some((_, at)) => pulse_now.duration_since(*at) < pulse::PULSE_GLOW,
            None => false,
        };
        // The 2026-12-26 task: Failed's sentence carries the first line of
        // the error that ended the last turn — the transcript's own
        // "error: <message>" notice, read back by the view.
        let failed_error = if pulse_state == pulse::LampState::Failed {
            self.failed_error_line()
        } else {
            None
        };
        let pulse_tooltip =
            pulse::lamp_tooltip(&pulse_state, pulse_answer, pulse_age, failed_error.as_deref());
        // The label and the sentence it brings: the sentence is the lamp's
        // tooltip, and it stands where the bars stood only with a label.
        // The 2026-12-30 task: the sentence the cell carries takes one
        // line only — cut at the column's width with a "…" tail — while
        // the tooltip keeps the whole sentence. The first frame has no
        // column width yet: the whole sentence stands until it lands.
        let label = pulse::lamp_label(&pulse_state);
        let sentence = label.map(|_| {
            let room = probe
                .borrow()
                .get("cell-speed-col")
                .map(|b| f32::from(b.size.width));
            match room {
                Some(room) => one_line_sentence(&pulse_tooltip, room, window),
                None => pulse_tooltip.clone(),
            }
        });
        let pulse_time = if self.active_running() {
            pulse_answer.map(|answer| pulse::phase_text(answer.phase_ms))
        } else {
            None
        };
        let speed_cell = if narrow {
            strip_cell(
                "speed",
                "SPEED",
                // The lamp beside the SPEED label — no time in the narrow
                // dock. The 2026-12-26 task: with a label, the label stands
                // beside the lamp, in red; no sentence.
                Some(
                    div()
                        .on_prepaint(probe_hook(
                            &probe,
                            "cell-speed-lamp".into(),
                        ))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(pulse::lamp_element(
                            &pulse_state,
                            pulse_beating,
                            Some(pulse_tooltip),
                        ))
                        .when_some(label, |lead, text| {
                            lead.child(
                                div()
                                    .whitespace_nowrap()
                                    .text_size(theme::DOCK_LABEL_SIZE)
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme::gauge_needle())
                                    .child(text),
                            )
                        }),
                ),
                String::new(),
                div().child(speed_value),
                theme::nn_ink(),
                StripBar::Columns(step_rates),
                speed_detail_left,
                speed_detail_right,
                None,
                theme::dock_cell_speed_tint(),
                theme::dock_cell_speed_color(),
                // The narrow dock's SPEED takes the rest of the row.
                None,
                &probe,
                window,
            )
        } else {
            speed_gauge_row(
                self.needle.x,
                // The dock task: the second needle's spring `x` during a
                // two-agent turn; `None` draws today's single needle.
                needle_b_x,
                self.needle_number,
                tremble_amp,
                needle_t,
                avg_tok_per_s,
                cache_percent,
                tokens_written,
                &step_rates,
                // The dock task: the agents' NOW rows and the task line
                // during a two-agent turn; `None` keeps today's rows.
                pair_now
                    .as_ref()
                    .map(|(rows, tasks, joining, building)| {
                        (rows.as_slice(), *tasks, *joining, *building)
                    }),
                &probe,
                window,
                // The lamp: [`speed_gauge_row`] places it absolute in the
                // corner beside the dial, probes it as `cell-speed-lamp`.
                pulse::lamp_element(&pulse_state, pulse_beating, Some(pulse_tooltip)),
                pulse_time,
                // The 2026-12-26 task: with a label, the label takes the
                // phase time's place at the bottom left and the sentence
                // takes the bars' place in the column.
                label,
                sentence,
                // The 2026-12-26 task: the gauge skips the needle layers
                // while the needle rides its own view — [`ChatView::render`]
                // wrote [`ChatView::needle_on_top_now`] this frame; off the
                // top, or with no sibling, the gauge draws them all, as
                // today.
                !self.needle_on_top_now,
            )
        };
        // The read and cached figures go only in the tooltip.
        let speed_el = speed_cell
            .id("strip-session-speed")
            .tooltip(move |_: &mut Window, cx: &mut App| {
                let text = speed_tooltip.clone();
                cx.new(|_| StripTooltip { text }).into()
            })
            .into_any_element();

        // The context detail task: whether the detail block is open.
        let detail_open = self.context_detail_open;
        // The dock task: during a two-agent turn the wide dock's CONTEXT part
        // is the new two-row cell — the header with the parts legend, then
        // one row per agent — with no detail block and no click. It keeps the
        // `footer` probe, the part the layout tests read as the dock's
        // bottom, and the full width of the left column.
        if let Some((rows, _, _, _)) = pair_now.as_ref() {
            let pair_cell = div()
                .flex()
                .flex_col()
                .w_full()
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("footer".into(), bounds);
                    }
                })
                .child(pair_context_cell(rows, window, &probe));
            return Some(StripParts::Cells {
                context: pair_cell.into_any_element(),
                speed: speed_el,
            });
        }
        // New dock step 1/3: the CONTEXT part — the detail block when open,
        // then the cell — with the `footer` probe, the part the layout
        // tests read as the dock's bottom. Its width follows the dock: two
        // thirds of the narrow row, the whole left column in the wide dock.
        let mut context_part = div()
            .flex()
            .flex_col()
            .when(narrow, |this| {
                this.w(relative(2. / 3.)).flex_shrink_0()
            })
            .when(!narrow, |this| this.w_full())
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("footer".into(), bounds);
                }
            });
        // The context detail task: the open detail block is the part's first
        // child — above the cell. The short-window fix caps it at 40% of
        // the window height so the cells below are never pushed out; the
        // content taller than that scrolls inside.
        if detail_open {
            let window_h = f32::from(window.bounds().size.height);
            context_part = context_part.child(context_detail_block(
                context_parts.as_ref(),
                &context_history,
                &context_largest,
                running,
                weak.clone(),
                &probe,
                px(0.4 * window_h),
            ));
        }
        context_part = context_part.child(context_cell);
        Some(StripParts::Cells {
            context: context_part.into_any_element(),
            speed: speed_el,
        })
    }

}