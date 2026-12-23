use super::*;
use gpui_kit::component::SemanticThemeTokens;

/// Status strip task STEP 3: the tooltip entity of the SESSION TOKENS
/// cell. The cached total is the one number the cells do not show: it lives
/// here, "38.5M more came from the cache".
struct StripTooltip {
    text: String,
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
            .text_color(theme::nn_dim_ink())
            .child(self.text.clone())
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

/// Status strip task STEP 3, window dock task STEP 3: one cell of the dock
/// — the small HUD label in the cell's colour, the main value (20 px,
/// `nn_ink` unless the caller passes amber), the optional bar and the one
/// muted line (12 px `#9DBDC4`). The cell's surface is a vertical gradient
/// from its tint to `#07131C`. The cells are equal width (`flex_1`), so a
/// number changing inside one never moves the layout; value and muted line
/// never wrap, so their height never changes either.
#[allow(clippy::too_many_arguments)]
fn strip_cell(
    label: &str,
    value: String,
    value_color: Hsla,
    bar: Option<StripBar>,
    muted: String,
    tint: Hsla,
    label_color: Hsla,
) -> Div {
    let mut cell = div()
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
        .px(px(8.))
        .py(px(6.))
        .child(theme::hud_label_in(label, label_color))
        .child(
            div()
                .text_size(px(20.))
                .text_color(value_color)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(value),
        );
    if let Some(bar) = bar {
        cell = cell.child(match bar {
            StripBar::Fill(fill, color, gradient) => strip_bar(fill, color, gradient),
            StripBar::Shares(read, written, read_color, written_color) => {
                strip_shares_bar(read, written, read_color, written_color)
            }
            StripBar::Columns(rates) => strip_columns_chart(&rates),
        });
    }
    cell.child(
        div()
            .text_size(theme::TEXT_LABEL)
            .text_color(theme::dock_cell_muted())
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .child(muted),
    )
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

/// Window dock task STEP 3: the SPEED cell's column chart — 16 px high, the
/// session's last 30 step rates, oldest first, each column at its share of
/// the maximum rate and the newest column in the cell's colour; the older
/// columns `#7D63E0`. A session with none (or a maximum of zero) shows the
/// empty track.
fn strip_columns_chart(rates: &[u32]) -> Div {
    let track = div()
        .w_full()
        .h(px(16.))
        .rounded(px(3.))
        .bg(theme::dock_bar_track())
        .flex()
        .flex_row()
        .items_end()
        .gap(px(1.))
        .overflow_hidden();
    let max = rates.iter().copied().max().unwrap_or(0);
    if max == 0 {
        return track;
    }
    let last = rates.len() - 1;
    let mut chart = track;
    for (i, rate) in rates.iter().enumerate() {
        // Scaled to their maximum; a small floor keeps a slow step visible.
        let height = (*rate as f32 / max as f32).max(0.06) * 16.;
        let color = if i == last {
            theme::dock_cell_speed_color()
        } else {
            theme::dock_speed_column()
        };
        chart = chart.child(div().flex_1().h(px(height)).bg(color));
    }
    chart
}

/// The 1 px separator between two cells: `#123039`, full height (window
/// dock task STEP 3).
fn strip_separator() -> Div {
    div().w_px().bg(theme::dock_cell_sep())
}

impl ChatView {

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

    /// Status strip task STEP 3: the status strip that replaces the footer
    /// line. It sits directly under the composer card — the caller adds it
    /// to the bottom stack, so it has the card's width and edges — in four
    /// cells with thin separators: TIME, CONTEXT, SESSION TOKENS and SPEED.
    /// Each cell carries a small HUD label, a main value and one muted
    /// line; a missing value is a dash. Under 700 px the four cells become
    /// two rows of two (`narrow`). The empty session, connecting and
    /// server-stopped states keep the footer's text: one muted line. The
    /// probe keeps the footer's keys — "footer" in both maps — so the
    /// layout tests measure the strip where they measured the footer.
    pub(crate) fn status_strip(
        &mut self,
        empty_session: bool,
        tokens: &SemanticThemeTokens,
        probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        text_probe: Rc<RefCell<HashMap<String, String>>>,
        narrow: bool,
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

        // The session's data for the four cells. Everything the cells read
        // is cloned out here, so the borrow ends before the ETA freeze is
        // written. Window dock task STEP 3: the SPEED cell also draws the
        // session's last 30 step rates (`step_rates`) as a column chart.
        let (
            running,
            waiting,
            compacting,
            step,
            jobs,
            context_tokens,
            cache_percent,
            tok_per_s,
            avg_tok_per_s,
            tokens_read,
            tokens_written,
            tokens_cached,
            progress,
            step_rates,
        ) = self
            .active_chat()
            .map(|chat| {
                (
                    chat.running,
                    chat.state.waiting_for_approval(),
                    matches!(chat.state.status, Status::Compacting),
                    chat.state.step,
                    chat.state.running_jobs,
                    chat.state.context_tokens,
                    chat.state.cache_percent,
                    chat.state.tok_per_s,
                    chat.state.avg_tok_per_s(),
                    chat.state.tokens_read,
                    chat.state.tokens_written,
                    chat.state.tokens_cached,
                    chat.state.todos
                        .as_deref()
                        .and_then(|todos| step_count(todos, chat.state.todos_stale))
                        .map(|count| count.progress),
                    chat.state.step_rates.clone(),
                )
            })
            .unwrap_or((
                false,
                false,
                false,
                0,
                0,
                None,
                None,
                None,
                None,
                0,
                0,
                0,
                None,
                Vec::new(),
            ));
        // Correction 1b: the strip's estimate is the active session's own.
        let eta = self
            .active
            .clone()
            .and_then(|id| self.session_eta_text(&id));
        // The TIME cell's elapsed label while the turn runs, and the idle
        // figures from the session's row: the worked time and the finish
        // clock. The row may not exist yet (a brand-new session); those
        // cells show their dash.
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
        let (worked, finished) = self
            .active
            .as_deref()
            .and_then(|id| self.rows.iter().find(|row| row.id == id))
            .map(|row| {
                (
                    worked_label(row.worked_ms),
                    Some(clock_label(row.updated, tz_offset, today)),
                )
            })
            .unwrap_or((None, None));

        // TIME: running — the elapsed label as the value ("24m") with the
        // progress bar and the estimate plus the step count under it
        // ("15–35m left · step 142", window dock task STEP 3); idle the
        // session's worked time and the finish clock. Compacting and waiting
        // for approval replace the main value, in amber.
        let time_value = if waiting {
            "WAITING FOR YOU".to_string()
        } else if compacting {
            "COMPACTING".to_string()
        } else if running {
            elapsed.clone().unwrap_or_else(|| "—".to_string())
        } else {
            worked.unwrap_or_else(|| "—".to_string())
        };
        let time_color = if waiting || compacting {
            theme::nn_amber()
        } else {
            theme::nn_ink()
        };
        // The bar row is always present — an empty track when idle — so the
        // cell's height never changes between states.
        let time_bar = Some(StripBar::Fill(
            progress.unwrap_or(0.0),
            theme::dock_cell_time_color(),
            None,
        ));
        let time_muted = if running {
            let step_part = state::time_running_muted(step, jobs);
            match &eta {
                Some(eta) => format!("{eta} · {step_part}"),
                None => step_part,
            }
        } else {
            match &finished {
                Some(finished) => format!("finished {finished}"),
                None => "—".to_string(),
            }
        };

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
        let context_muted = format!(
            "{} of {}",
            match context_tokens {
                Some(tokens) => state::short_number(tokens),
                None => "—".to_string(),
            },
            state::short_number(CONTEXT_WINDOW),
        );
        let context_color = if context_amber {
            theme::nn_amber()
        } else {
            theme::nn_ink()
        };
        let context_bar = Some(StripBar::Fill(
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
        ));

        // SESSION TOKENS: read + written, with the split under it. The
        // cached total lives only in the tooltip.
        let tokens_value =
            state::short_number(tokens_read.saturating_add(tokens_written));
        let tokens_muted_line = state::tokens_muted(tokens_read, tokens_written);
        let tooltip_text = state::tokens_tooltip(tokens_cached);

        // SPEED: the last step's rate, the session average and the cache
        // share under it.
        let speed_value = match tok_per_s {
            Some(rate) => format!("{rate} tok/s"),
            None => "—".to_string(),
        };
        let speed_muted_line = state::speed_muted(avg_tok_per_s, cache_percent);

        // The whole line, for the text probe: the four main values joined,
        // as the footer joined its parts.
        text_probe.borrow_mut().insert(
            "footer".into(),
            [
                time_value.clone(),
                context_value.clone(),
                tokens_value.clone(),
                speed_value.clone(),
            ]
            .join(" · "),
        );

        // Window dock task STEP 3: the four cells — TIME, CONTEXT, TOKENS,
        // SPEED — each with its tint, its HUD label in the cell's colour and
        // its own bar: TIME a progress bar, CONTEXT a cyan → magenta gradient
        // (amber from 80 %), TOKENS the read/written shares, SPEED a column
        // chart of the session's last 30 step rates.
        let time_cell = strip_cell(
            "TIME",
            time_value,
            time_color,
            time_bar,
            time_muted,
            theme::dock_cell_time_tint(),
            theme::dock_cell_time_color(),
        );
        let context_cell = strip_cell(
            "CONTEXT",
            context_value,
            context_color,
            context_bar,
            context_muted,
            theme::dock_cell_context_tint(),
            theme::dock_cell_context_color(),
        );
        // The TOKENS bar shows the share read (#FF7DB8) and written
        // (#B0205F) of the session's tokens; the cached total lives only in
        // the tooltip.
        let tokens_cell = strip_cell(
            "TOKENS",
            tokens_value,
            theme::nn_ink(),
            Some(StripBar::Shares(
                tokens_read,
                tokens_written,
                theme::dock_cell_tokens_color(),
                theme::dock_tokens_written(),
            )),
            tokens_muted_line,
            theme::dock_cell_tokens_tint(),
            theme::dock_cell_tokens_color(),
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
            "SPEED",
            speed_value,
            theme::nn_ink(),
            Some(StripBar::Columns(step_rates)),
            speed_muted_line,
            theme::dock_cell_speed_tint(),
            theme::dock_cell_speed_color(),
        );

        let mut strip = div()
            .flex()
            .flex_shrink_0()
            .w_full()
            // Window dock task STEP 2: the cell strip lives in the bottom
            // dock now, and the dock carries the side padding (18 px) and the
            // bottom spacing; the strip keeps no padding of its own. Window
            // dock task STEP 3: the cells touch the 1 px separators — no
            // gaps between them.
            .flex_col()
            .gap_2()
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("footer".into(), bounds);
                }
            });
        if narrow {
            // Under 700 px the four cells become two rows of two.
            strip = strip
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .w_full()
                        .child(time_cell)
                        .child(strip_separator())
                        .child(context_cell),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .w_full()
                        .child(tokens_cell)
                        .child(strip_separator())
                        .child(speed_cell),
                );
        } else {
            strip = strip.child(
                div()
                    .flex()
                    .flex_row()
                    .w_full()
                    .child(time_cell)
                    .child(strip_separator())
                    .child(context_cell)
                    .child(strip_separator())
                    .child(tokens_cell)
                    .child(strip_separator())
                    .child(speed_cell),
            );
        }
        Some(strip)
    }

}