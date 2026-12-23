use super::*;
use gpui_kit::component::SemanticThemeTokens;

/// Status strip task STEP 3: the tooltip entity of the SESSION TOKENS
/// cell. The cached total is the one number the cells do not show: it lives
/// here, "38.5M more came from the cache". Dock-polish task STEP 3: the
/// card carries the window's font family set on itself, and every text its
/// explicit colour — [`strip_tooltip_lines`] is the single source the
/// contrast test in layout_test.rs walks.
pub(crate) struct StripTooltip {
    text: String,
}

/// The tooltip's text as it draws: one line with its explicit colour.
pub(crate) fn strip_tooltip_lines(text: &str) -> Vec<(String, Hsla)> {
    vec![(text.to_string(), theme::nn_dim_ink())]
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

/// Window dock task STEP 3: what a cell draws where the old 3 px bar sat.
/// The cells are equal width (`flex_1`), so every bar is a relative length
/// and follows the cell's width (four cells, or two rows of two when
/// narrow).
enum StripBar {
    /// A single fill at `fill` of the track — solid `color`, or a left-to-
    /// right `from` → `to` gradient when `gradient` is `Some` (CONTEXT).
    Fill(f64, Hsla, Option<(Hsla, Hsla)>),
    /// Two shares of the track (TOKENS): `read` and `written` token counts
    /// drawn as their share of the total, in `read_color` and
    /// `written_color`.
    Shares(u64, u64, Hsla, Hsla),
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
/// difference of the two fonts' baseline offsets at that line height. Returns
/// `(label drop, row height)` — the row height fits the lower of the two line
/// boxes, the same in every cell because the fonts and sizes are fixed.
fn row1_baseline(window: &Window) -> (Pixels, Pixels) {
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
    let drop = (baseline_value - baseline_label).max(0.0);
    let row_h = f32::from(theme::DOCK_CELL_ROW1_H)
        .max(drop + f32::from(theme::DOCK_CELL_ROW1_L))
        .ceil();
    (px(drop), px(row_h))
}

/// Status strip task STEP 3, window dock task STEP 3, dock-polish task
/// STEP 1, dock cells task STEP 2: one cell of the dock — three rows at fixed
/// heights, the same in the four cells. Row 1: the small HUD label in the
/// cell's colour (13 px) at the left edge and the main value (24 px, `nn_ink`
/// unless the caller passes amber) ending at the right padding, on one
/// baseline. Row 2: the bar in its fixed-height row (16 px; the thin bars
/// centred in it). Row 3: the detail in two parts, one at the left edge and
/// one at the right (15 px `#A8C6CC`). The cell keeps 18 px of padding inside;
/// the four cells fill the dock edge to edge and down to the window's bottom
/// edge. Every row is a fixed height, so the four cells keep the same height
/// whatever they show.
#[allow(clippy::too_many_arguments)]
fn strip_cell(
    cell: &str,
    label: &str,
    value: String,
    value_color: Hsla,
    bar: StripBar,
    detail_left: String,
    detail_right: String,
    tint: Hsla,
    label_color: Hsla,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    window: &Window,
) -> Div {
    let (label_drop, row1_h) = row1_baseline(window);
    div()
        .on_prepaint(probe_hook(probe, format!("cell-{cell}")))
        .flex_1()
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
        // Row 1: the label at the left edge, the value ending at the right
        // padding, on one baseline (the label pushed down by `label_drop`).
        // The label shrinks first (ellipsis); the value keeps its width.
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
                        .on_prepaint(probe_hook(probe, format!("cell-{cell}-label")))
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .mt(label_drop)
                        .font_family(theme::MONO)
                        .font_weight(FontWeight::NORMAL)
                        .text_size(theme::DOCK_LABEL_SIZE)
                        .line_height(theme::DOCK_CELL_ROW1_L)
                        .text_color(label_color)
                        .child(label.to_string()),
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
        // Row 3: the detail in two parts — one at the left edge, one at the
        // right. The left part shrinks first (ellipsis); the right keeps its
        // width. A fixed height keeps the four cells equal.
        .child(
            div()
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
                        .text_color(theme::dock_cell_muted())
                        .child(detail_right),
                ),
        )
}

/// The cell's bar row: one fixed height (16 px, dock-polish task STEP 1) so
/// the four cells' bar rows sit at the same height, whatever the bar. The
/// thin bars (6 px) are centred in it; the SPEED chart fills the row.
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
            StripBar::Shares(read, written, read_color, written_color) => {
                strip_shares_bar(*read, *written, *read_color, *written_color)
            }
            StripBar::Columns(rates) => strip_columns_chart(rates, cell, probe),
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

/// Window dock task STEP 3: the TOKENS bar — the read share (`read_color`)
/// and the written share (`written_color`) of the track, each at its share
/// of the two counts.
fn strip_shares_bar(read: u64, written: u64, read_color: Hsla, written_color: Hsla) -> Div {
    let total = read as f64 + written as f64;
    let read_share = if total > 0. { read as f64 / total } else { 0. };
    let written_share = if total > 0. { written as f64 / total } else { 0. };
    div()
        .w_full()
        .h(px(6.))
        .rounded(px(3.))
        .bg(theme::dock_bar_track())
        .overflow_hidden()
        .flex()
        .flex_row()
        .when(read_share > 0., |this| {
            this.child(
                div()
                    .w(relative(read_share as f32))
                    .h(px(6.))
                    .bg(read_color),
            )
        })
        .when(written_share > 0., |this| {
            this.child(
                div()
                    .w(relative(written_share as f32))
                    .h(px(6.))
                    .bg(written_color),
            )
        })
}

/// The SPEED cell's column chart (window dock task STEP 3, dock-polish task
/// STEP 1): the session's step rates as columns on a dark track — always 30
/// slots of equal width, filled from the right: the newest rate sits at the
/// right edge, empty slots stay empty. Each column is scaled to the maximum
/// rate (a rate above zero always shows at least a sliver); the newest column
/// is the cell's colour (`#C95EFF`), the older ones `#7D63E0`. A session with
/// none shows the empty track. `cell` is the SPEED cell's key; every filled
/// column gets its bounds probed as `cell-{cell}-col-{slot}` for the layout
/// tests (dock-polish task STEP 1).
fn strip_columns_chart(
    rates: &[u32],
    cell: &str,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    const SLOTS: usize = 30;
    let track = div()
        .w_full()
        .h(theme::DOCK_BAR_ROW_H)
        .rounded(px(3.))
        .bg(theme::dock_bar_track())
        .flex()
        .flex_row()
        .items_end()
        .overflow_hidden();
    // The chart shows the last 30 rates; the newest sits at the right edge.
    let shown = &rates[rates.len().saturating_sub(SLOTS)..];
    let max = rates.iter().copied().max().unwrap_or(0);
    let mut chart = track;
    for slot in 0..SLOTS {
        // Counting from the right, slot `SLOTS - 1` is the newest sample:
        // the sample for this slot sits `SLOTS - 1 - slot` slots from the
        // right edge, when the chart holds that many samples.
        let offset = (SLOTS - 1 - slot) as isize;
        let child = if offset < shown.len() as isize {
            let rate = shown[shown.len() - 1 - offset as usize];
            // Scaled to their maximum; a small floor keeps a slow step
            // visible.
            let height = if max == 0 {
                0.
            } else {
                ((rate as f32 / max as f32).max(0.06)) * f32::from(theme::DOCK_BAR_ROW_H)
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
                    .h(px(height))
                    .bg(color),
            )
        } else {
            None
        };
        // One of the 30 slots: equal width, the column (when the slot holds
        // a sample) filling it from the bottom. Empty slots stay empty.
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
    chart
}

/// The 1 px separator between two cells: `#123039`, full height (window
/// dock task STEP 3).
fn strip_separator() -> Div {
    div().w_px().bg(theme::dock_cell_sep())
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
    /// name and its width in px (the sign's viewBox width, drawn at the
    /// title bar's height). `Some` only when the turn is not running, not
    /// waiting and not compacting, from the active row's `last_end` — the
    /// same field the sidebar's `end_mark` reads.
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
                    "completed" => Some(("end_finished.svg", 161.4)),
                    "error" => Some(("end_ko.svg", 104.6)),
                    "aborted" | "max-tokens" | "step-limit" | "open" => {
                        Some(("end_stopped.svg", 103.2))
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
    /// to the bottom dock, edge to edge and down to the window's bottom edge —
    /// in three cells with thin separators: CONTEXT, SESSION TOKENS and
    /// SPEED, one row at every width (the TIME cell moved to the title bar).
    /// Each cell carries a small HUD label, a main value, the bar and
    /// one detail line; a missing value is a dash. The empty session,
    /// connecting and server-stopped states keep the footer's text: one
    /// muted line. The probe keeps the footer's keys — "footer" in both
    /// maps — so the layout tests measure the strip where they measured the
    /// footer.
    pub(crate) fn status_strip(
        &mut self,
        window: &Window,
        empty_session: bool,
        tokens: &SemanticThemeTokens,
        probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        text_probe: Rc<RefCell<HashMap<String, String>>>,
    ) -> Option<Div> {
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
            return Some(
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
                    .child(status_text),
            );
        }

        // The session's data for the three cells. Everything the cells read
        // is cloned out here. Window dock task STEP 3: the SPEED cell also
        // draws the session's last 30 step rates (`step_rates`) as a column
        // chart.
        let (
            context_tokens,
            cache_percent,
            tok_per_s,
            avg_tok_per_s,
            tokens_read,
            tokens_written,
            tokens_cached,
            step_rates,
        ) = self
            .active_chat()
            .map(|chat| {
                (
                    chat.state.context_tokens,
                    chat.state.cache_percent,
                    chat.state.tok_per_s,
                    chat.state.avg_tok_per_s(),
                    chat.state.tokens_read,
                    chat.state.tokens_written,
                    chat.state.tokens_cached,
                    chat.state.step_rates.clone(),
                )
            })
            .unwrap_or((
                None,
                None,
                None,
                None,
                0,
                0,
                0,
                Vec::new(),
            ));

        // CONTEXT: the context window's use, "69%" over the bar and
        // "90K of 131K"; value and bar amber from 80 %, the bar a cyan →
        // magenta gradient below it (window dock task STEP 3).
        let (context_percent, context_amber) =
            match state::context_percent(context_tokens, CONTEXT_WINDOW) {
                Some((percent, amber)) => (Some(percent), amber),
                None => (None, false),
            };
        let context_value = match context_percent {
            Some(percent) => format!("{percent}%"),
            None => "—".to_string(),
        };
        // CONTEXT, dock cells task STEP 2: the detail in two parts — the
        // empty left part and the context use at the right edge ("8K / 131K").
        let (context_detail_left, context_detail_right) =
            state::context_detail(context_tokens, CONTEXT_WINDOW);
        let context_color = if context_amber {
            theme::nn_amber()
        } else {
            theme::nn_ink()
        };

        // SESSION TOKENS, dock cells task STEP 2: the detail in two parts —
        // what was read at the left edge, what was written at the right. The
        // cached total lives only in the tooltip.
        let tokens_value =
            state::short_number(tokens_read.saturating_add(tokens_written));
        let (tokens_detail_left, tokens_detail_right) =
            state::tokens_muted(tokens_read, tokens_written);
        let tooltip_text = state::tokens_tooltip(tokens_cached);

        // SPEED, dock cells task STEP 2: the detail in two parts — the cache
        // share at the left edge, the session average at the right.
        let speed_value = match tok_per_s {
            Some(rate) => format!("{rate} tok/s"),
            None => "—".to_string(),
        };
        let (speed_detail_left, speed_detail_right) =
            state::speed_muted(avg_tok_per_s, cache_percent);

        // The whole line, for the text probe: the three main values joined,
        // as the footer joined its parts.
        text_probe.borrow_mut().insert(
            "footer".into(),
            [
                context_value.clone(),
                tokens_value.clone(),
                speed_value.clone(),
            ]
            .join(" · "),
        );

        // Window dock task STEP 3, dock-polish task STEP 1, dock cells task
        // STEP 2: the three cells — CONTEXT, TOKENS, SPEED — each with
        // its tint, its HUD label in the cell's colour and its own bar:
        // CONTEXT a cyan → magenta gradient (amber from 80 %), TOKENS the
        // read/written shares, SPEED a column chart of the session's last 30
        // step rates, filled from the right. The cells fill the dock edge to
        // edge, in one row at every width.
        let context_cell = strip_cell(
            "context",
            "CONTEXT",
            context_value,
            context_color,
            StripBar::Fill(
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
            context_detail_left,
            context_detail_right,
            theme::dock_cell_context_tint(),
            theme::dock_cell_context_color(),
            &probe,
            window,
        );
        // The TOKENS bar shows the share read (#FF7DB8) and written
        // (#B0205F) of the session's tokens; the cached total lives only in
        // the tooltip.
        let tokens_cell = strip_cell(
            "tokens",
            "TOKENS",
            tokens_value,
            theme::nn_ink(),
            StripBar::Shares(
                tokens_read,
                tokens_written,
                theme::dock_cell_tokens_color(),
                theme::dock_tokens_written(),
            ),
            tokens_detail_left,
            tokens_detail_right,
            theme::dock_cell_tokens_tint(),
            theme::dock_cell_tokens_color(),
            &probe,
            window,
        )
        // The cached total goes only in the tooltip. The `id` wraps the
        // cell in a Stateful, which is where the fluent tooltip lives (the
        // sidebar rows do the same).
        .id("strip-session-tokens")
        .tooltip(move |_: &mut Window, cx: &mut App| {
            let text = tooltip_text.clone();
            cx.new(|_| StripTooltip { text }).into()
        });
        let speed_cell = strip_cell(
            "speed",
            "SPEED",
            speed_value,
            theme::nn_ink(),
            StripBar::Columns(step_rates),
            speed_detail_left,
            speed_detail_right,
            theme::dock_cell_speed_tint(),
            theme::dock_cell_speed_color(),
            &probe,
            window,
        );

        let mut strip = div()
            .flex()
            .flex_shrink_0()
            .w_full()
            // Window dock task STEP 2, dock-polish task STEP 1: the cell
            // strip lives in the bottom dock and fills it edge to edge and
            // down to the window's bottom edge — no side margin, no gap
            // below; each cell carries its own 18 px of padding inside. The
            // cells touch the 1 px separators — no gaps between them.
            .flex_col()
            .gap_2()
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("footer".into(), bounds);
                }
            });
        strip = strip.child(
            div()
                .flex()
                .flex_row()
                .w_full()
                .child(context_cell)
                .child(strip_separator())
                .child(tokens_cell)
                .child(strip_separator())
                .child(speed_cell),
        );
        Some(strip)
    }

}