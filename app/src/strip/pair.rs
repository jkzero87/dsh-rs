//! The two-agent wide dock's strip pieces: the CONTEXT cell and the NOW column.
use super::*;

/// The dock task: the "A … · B …" join as elements — each segment's
/// letter in the agent's needle colour ([`theme::pair_needle_colors`],
/// the one shared source with the needles in gauge.rs and needle_view.rs),
/// the values and the separators in the row's own text colour, font and
/// size. `letter_probe` — the narrow dock's CONTEXT cell passes none.
pub(super) fn pair_join_row(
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
pub(super) fn pair_context_cell(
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
    let word_color = match row.now_word.as_str() {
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
                        .child(row.now_word.clone()),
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
pub(super) fn pair_now_column(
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
