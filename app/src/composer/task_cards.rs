//! The composer's task section and queue card.
use super::*;

impl ChatView {
    pub(crate) fn task_section(
        &self,
        weak: WeakEntity<ChatView>,
        probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        dock: bool,
    ) -> Option<AnyElement> {
        // Design task step 5: the task list is the composer card's first
        // line. Collapsed by default it reads "TASK 2/4" + a segment bar +
        // the current task; a click expands the full list. The fold state is
        // kept per session. With no task list the line is absent and the
        // textarea is the first child.
        let task_section: Option<AnyElement> = self
            .active_chat()
            .map(|chat| {
                let todos = chat.state.todos.clone();
                // The 2026-12-30 task: the piece of each task of the list —
                // the writing agent, its write+review+fix sum of this turn
                // and whether a step runs now — read off the pair steps that
                // exist today; a task that never started carries `None`.
                let pieces = todos
                    .as_ref()
                    .map(|todos| {
                        (0..todos.len())
                            .map(|index| pair_state::piece_time(&chat.state, index))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                // The early piece: whether the task's piece was written
                // early — a write step of the current turn with `early`
                // true; the dock prefixes the row's title with it.
                let early = todos
                    .as_ref()
                    .map(|todos| {
                        (0..todos.len())
                            .map(|index| pair_state::piece_early(&chat.state, index))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                (
                    todos,
                    chat.todo_folded,
                    chat.state.todos_stale,
                    pieces,
                    early,
                )
            })
            .and_then(|(todos, folded, stale, pieces, early)| {
                let todos = todos?;
                if todos.is_empty() {
                    return None;
                }
                // Window task: in the dock the folded card is gone — the
                // title bar's counter carries the fold — and the unfolded
                // one is only the list, without the header line.
                if dock && folded {
                    return None;
                }
                // STEP 1 of the status strip task: one pure count behind the
                // line — the word (TASK/STEP/DONE), the current position
                // ("STEP 3/4", not the finished count) and the bar's half
                // segment. The same function feeds the sidebar's running row
                // and the time estimate.
                let count = step_count(&todos, stale)?;
                let mut section = div()
                    .id("todo-card")
                    .flex()
                    .flex_col()
                    .w_full()
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("todo-card".into(), bounds);
                        }
                    });
                // The first line: TASK n/m, the progress bar and the current
                // task. A click folds or unfolds the full list; the chevron
                // is a fixed-width MONO box (Dosis has no ▸/▾ glyphs).
                let weak_fold = weak.clone();
                let task_line = div()
                    .id("todo-header")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .w_full()
                    // Dock cells task STEP 2: in the dock the step line starts
                    // on the same vertical line as the text box's left border,
                    // so the header carries no horizontal padding of its own;
                    // the empty card keeps its 12 px.
                    .when(!dock, |this| this.px_3())
                    .py_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::nn_row_hover()))
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak_fold.upgrade() {
                            view.update(cx, |view, cx| {
                                if let Some(chat) = view.active_chat_mut() {
                                    chat.todo_folded = !chat.todo_folded;
                                }
                                cx.notify();
                            });
                        }
                    })
                    // STEP 1 of the status strip task: the word (TASK/STEP/
                    // DONE) and the current position — "STEP 3/4" while the
                    // third item runs, not the finished count "2/4". Window
                    // dock task STEP 3: in the dock the counter is one small
                    // solid cyan tag — `#22E4F2` with `#04141B` text — and
                    // the bar is 22 x 6 px segments: done cyan, current
                    // magenta `#FF2E88`, pending `#17404A`.
                    .when(dock, |this| {
                        this.child(
                            div()
                                .bg(theme::dock_tag_bg())
                                .text_color(theme::dock_tag_text())
                                .rounded(px(3.))
                                .px(px(6.))
                                .py(px(1.))
                                .font_family(theme::MONO)
                                .text_size(theme::TEXT_LABEL)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!(
                                    "{} {}/{}",
                                    count.word, count.current, count.total
                                )),
                        )
                    })
                    .when(!dock, |this| {
                        this.child(theme::hud_label(count.word))
                            .child(
                                div()
                                    .font_family(theme::MONO)
                                    .text_size(theme::TEXT_LABEL)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::nn_cyan())
                                    .child(format!("{}/{}", count.current, count.total)),
                            )
                    })
                    // The bar: completed segments full, the current one at
                    // half brightness, the rest empty; no half segment when
                    // the list is stale or all done.
                    .when(dock, |this| {
                        this.child(theme::dock_segment_bar(
                            count.completed,
                            count.half,
                            count.total,
                        ))
                    })
                    .when(!dock, |this| {
                        this.child(theme::segment_bar_step(
                            count.completed,
                            count.half,
                            count.total,
                        ))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::TEXT_SMALL)
                            .text_color(theme::nn_dim_ink())
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            // Window dock task STEP 2: the counter beside the
                            // text already says "STEP 3/4", so the item text
                            // does not repeat it — display only, the stored
                            // item keeps its prefix.
                            .child(
                                count
                                    .current_content
                                    .as_deref()
                                    .map(strip_step_prefix)
                                    .unwrap_or_default(),
                            ),
                    )
                    .child(marker_box(if folded { "▸" } else { "▾" }));
                // Window task: the dock draws no header line — folded, the
                // card is gone; unfolded, only the list shows.
                if !dock {
                    section = section.child(task_line);
                }
                if !folded {
                    for (index, entry) in todos.iter().enumerate() {
                        // The 2026-12-21 task: while the list is stale the
                        // in-progress item takes the neutral pending mark —
                        // a turn ended with the list unfinished, so nothing
                        // may look like it is running.
                        let shown = todo_shown_status(entry.status, stale);
                        let (marker_color, text_color) = match shown {
                            TodoStatus::Completed => (theme::nn_cyan(), theme::nn_dim_ink()),
                            TodoStatus::InProgress => (theme::nn_amber(), theme::nn_ink()),
                            TodoStatus::Pending => (theme::nn_dim_ink(), theme::nn_ink()),
                        };
                        let mut row = div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .w_full()
                            .px_3()
                            .text_size(theme::TEXT_SMALL)
                            .child(
                                div()
                                    .w(px(14.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .font_family(theme::MONO)
                                    .text_color(marker_color)
                                    .child(shown.marker()),
                            );
                        // The 2026-12-30 task: during and after a two-agent
                        // turn, the row of a task whose piece ran in this turn
                        // carries at its right the writing agent's letter in
                        // its needle colour ([`theme::pair_needle_colors`]) and
                        // the piece's time — a running piece counts up with
                        // the clock that moves the dock, a finished one reads
                        // its frozen sum. The title gives way with an
                        // ellipsis; the letter and the time never shrink. A
                        // piece that never started — and a one-agent turn,
                        // where no piece exists — keeps the row as today.
                        match pieces.get(index).cloned().flatten() {
                            Some((agent, time, _)) => {
                                let (needle_a, needle_b) = theme::pair_needle_colors();
                                let letter_color =
                                    if agent == "B" { needle_b } else { needle_a };
                                let time_text = pair_state::format_duration(time);
                                let title_probe = probe.clone();
                                let letter_probe = probe.clone();
                                let time_probe = probe.clone();
                                row = row
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .text_color(text_color)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .on_prepaint(move |bounds, _, _| {
                                                title_probe.borrow_mut().insert(
                                                    format!("todo-row-{index}-title"),
                                                    bounds,
                                                );
                                            })
                                            // The early piece: the dock's
                                            // row prefixes the title with
                                            // "early · " — the agent began
                                            // it on top of the other
                                            // agent's unfinished work.
                                            .child(
                                                if dock
                                                    && early
                                                        .get(index)
                                                        .copied()
                                                        .unwrap_or(false)
                                                {
                                                    format!("early · {}", entry.content)
                                                } else {
                                                    entry.content.clone()
                                                },
                                            ),
                                    )
                                    .child(
                                        div()
                                            .whitespace_nowrap()
                                            .flex_shrink_0()
                                            .text_color(letter_color)
                                            .on_prepaint(move |bounds, _, _| {
                                                letter_probe.borrow_mut().insert(
                                                    format!("todo-row-{index}-letter"),
                                                    bounds,
                                                );
                                            })
                                            .child(agent),
                                    )
                                    .child(
                                        div()
                                            .whitespace_nowrap()
                                            .flex_shrink_0()
                                            .text_color(theme::nn_dim_ink())
                                            .on_prepaint(move |bounds, _, _| {
                                                time_probe.borrow_mut().insert(
                                                    format!("todo-row-{index}-time"),
                                                    bounds,
                                                );
                                            })
                                            .child(time_text),
                                    );
                            }
                            None => {
                                row = row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        // STEP 1 of the status strip task: a
                                        // long item wraps to a second line
                                        // instead of being cut.
                                        .line_clamp(2)
                                        .text_color(text_color)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(entry.content.clone()),
                                );
                            }
                        }
                        section = section.child(row);
                    }
                }
                Some(section.into_any_element())
            });

        task_section
    }

    pub(crate) fn queue_card(&self, weak: WeakEntity<ChatView>, probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>, tokens: &SemanticThemeTokens) -> AnyElement {
        // Piece 10 step 7: the queue card sits above the composer. Messages
        // typed while the session runs wait here, in order. Every row is
        // drawn — the index given to send_now and drop_queued is the real
        // queue index — but the card is at most three rows high and the rest
        // scrolls inside it (the same overflow_y_scrollbar the sidebar rows
        // use). Each row carries the queued text, a ghost "Send now" that
        // jumps it to the front and an "x" that drops it. The card carries
        // the composer's surfaces so the two read as one stack. The 2026-12-26
        // task: the "Send now" texts join the running turn — each draws
        // below the queue rows with the muted label "Joins at the next step"
        // and no buttons, until its `user/message` event takes it away.
        let queue_slot: AnyElement = {
            let (queue, joining): (Vec<String>, Vec<String>) = self
                .active_chat()
                .map(|chat| (chat.queue.clone(), chat.joining.clone()))
                .unwrap_or_default();
            if queue.is_empty() && joining.is_empty() {
                div().into_any_element()
            } else {
                let mut card = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(10.))
                    .bg(theme::nn_card())
                    .border_1()
                    .border_color(theme::nn_line())
                    .mb_2()
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("queue".into(), bounds);
                        }
                    });
                // The rows live in a scroll region capped at three rows;
                // more than three and the overflow scrolls inside the card.
                let mut rows = div()
                    .max_h(QUEUE_ROW_H * 3.)
                    .overflow_y_scrollbar();
                for (index, stored) in queue.into_iter().enumerate() {
                    let weak_send = weak.clone();
                    let weak_drop = weak.clone();
                    let text_probe = self.text_probe.clone();
                    // Attachments task (Juan 2026-12-25): the queued text
                    // splits — the preview shows the text, the attachments
                    // draw as cards beside it; the markers never show.
                    let (row_body, row_attachments) = attachments::split(&stored);
                    let row_text = first_line_preview(&row_body, 80);
                    let row_text_probe = row_text.clone();
                    rows = rows.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .on_prepaint({
                                let probe = probe.clone();
                                let text_probe = text_probe.clone();
                                move |bounds, _, _| {
                                    probe.borrow_mut().insert(
                                        format!("queue-row-{index}"),
                                        bounds,
                                    );
                                    text_probe.borrow_mut().insert(
                                        format!("queue-row-{index}"),
                                        row_text_probe.clone(),
                                    );
                                }
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(tokens.colors.foreground)
                                    .child(row_text.clone()),
                            )
                            .when(!row_attachments.is_empty(), |this| {
                                let mut cards = div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.));
                                for attachment in &row_attachments {
                                    cards = cards
                                        .child(attachment_thumb(attachment, px(28.), px(60.)));
                                }
                                this.child(cards)
                            })
                            .child(
                                Button::new(format!("queue-send-now-{index}"))
                                    .label("Send now")
                                    .ghost()
                                    .xsmall()
                                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                        if let Some(view) = weak_send.upgrade() {
                                            view.update(cx, |view, cx| {
                                                view.send_now(index, cx)
                                            });
                                        }
                                    }),
                            )
                            .child(
                                Button::new(format!("queue-drop-{index}"))
                                    .label("x")
                                    .ghost()
                                    .xsmall()
                                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                        if let Some(view) = weak_drop.upgrade() {
                                            view.update(cx, |view, cx| {
                                                view.drop_queued(index, cx)
                                            });
                                        }
                                    }),
                            ),
                    );
                }
                // The 2026-12-26 task: the joining rows — the texts "Send
                // now" sent to the running turn. The muted label, no
                // buttons: the turn takes each at its next step, and its
                // `user/message` event takes the row away. The queue rows
                // keep their real indices above.
                for (index, stored) in joining.into_iter().enumerate() {
                    let text_probe = self.text_probe.clone();
                    let (row_body, row_attachments) = attachments::split(&stored);
                    let row_text = first_line_preview(&row_body, 80);
                    let row_text_probe = row_text.clone();
                    rows = rows.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .on_prepaint({
                                let probe = probe.clone();
                                let text_probe = text_probe.clone();
                                move |bounds, _, _| {
                                    probe.borrow_mut().insert(
                                        format!("joining-row-{index}"),
                                        bounds,
                                    );
                                    text_probe.borrow_mut().insert(
                                        format!("joining-row-{index}"),
                                        row_text_probe.clone(),
                                    );
                                }
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(tokens.colors.foreground)
                                    .child(row_text.clone()),
                            )
                            .when(!row_attachments.is_empty(), |this| {
                                let mut cards = div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.));
                                for attachment in &row_attachments {
                                    cards = cards
                                        .child(attachment_thumb(attachment, px(28.), px(60.)));
                                }
                                this.child(cards)
                            })
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors.muted_foreground)
                                    .child("Joins at the next step"),
                            ),
                    );
                }
                card = card.child(rows);
                card.into_any_element()
            }
        };

        queue_slot
    }
}
