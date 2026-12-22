use super::*;
use gpui_kit::component::SemanticThemeTokens;

impl ChatView {

    pub(crate) fn folder_and_effort_controls(&self, weak: WeakEntity<ChatView>, tokens: &SemanticThemeTokens) -> (AnyElement, impl IntoElement) {
        // Piece 10 step 6b: the folder and effort controls move into the
        // composer card's bottom row. The folder always shows the folder
        // name (also for the default folder) and keeps a down chevron and
        // a click while the session has no messages — the first prompt
        // records the folder server-side — and becomes a plain label
        // after; the effort dropdown rides every prompt, so a change
        // applies from the next message on.
        let folder_editable = self
            .active_chat()
            .is_some_and(|chat| chat.state.items.is_empty());
        let folder_path = self
            .active_chat()
            .and_then(|chat| chat.folder.clone())
            .unwrap_or_else(|| self.cwd.clone());
        let effort_value = self
            .active_chat()
            .map(|chat| chat.effort.clone())
            .unwrap_or_else(|| self.default_effort.clone());
        let folder_label: SharedString = folder_name(&folder_path).into();
        let text_probe = self.text_probe.clone();
        let label_probe = folder_label.clone();
        let folder_control: AnyElement = if folder_editable {
            let weak_pick = weak.clone();
            Button::new("folder-control")
                .label(folder_label.clone())
                .ghost()
                .xsmall()
                .dropdown_caret(true)
                .min_w_0()
                .on_prepaint({
                    let text_probe = text_probe.clone();
                    move |_, _, _| {
                        text_probe
                            .borrow_mut()
                            .insert("folder-label".into(), label_probe.to_string());
                    }
                })
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak_pick.upgrade() {
                        view.update(cx, |view, cx| view.pick_folder(cx));
                    }
                })
                .into_any_element()
        } else {
            div()
                .id("folder-control")
                .min_w_0()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_sm()
                .text_color(tokens.colors.muted_foreground)
                .on_prepaint({
                    let text_probe = text_probe.clone();
                    move |_, _, _| {
                        text_probe
                            .borrow_mut()
                            .insert("folder-label".into(), label_probe.to_string());
                    }
                })
                .child(folder_label.clone())
                .into_any_element()
        };
        let weak_effort = weak.clone();
        let effort_control = Button::new("effort-control")
            .label(effort_label(&effort_value))
            .ghost()
            .xsmall()
            .dropdown_caret(true)
            .flex_shrink_0()
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                for (label, value) in EFFORT_CHOICES {
                    let weak_item = weak_effort.clone();
                    let value = value.to_string();
                    let checked = value == effort_value;
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(checked)
                            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                if let Some(view) = weak_item.upgrade() {
                                    view.update(cx, |view, cx| {
                                        view.set_effort(&value, cx);
                                    });
                                }
                            }),
                    );
                }
                menu
            });
        (folder_control, effort_control)
    }

    pub(crate) fn task_section(&self, weak: WeakEntity<ChatView>, probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>) -> Option<AnyElement> {
        // Design task step 5: the task list is the composer card's first
        // line. Collapsed by default it reads "TASK 2/4" + a segment bar +
        // the current task; a click expands the full list. The fold state is
        // kept per session. With no task list the line is absent and the
        // textarea is the first child.
        let task_section: Option<AnyElement> = self
            .active_chat()
            .map(|chat| {
                (
                    chat.state.todos.clone(),
                    chat.todo_folded,
                    chat.state.todos_stale,
                )
            })
            .and_then(|(todos, folded, stale)| {
                let todos = todos?;
                if todos.is_empty() {
                    return None;
                }
                let done = todos
                    .iter()
                    .filter(|t| t.status == TodoStatus::Completed)
                    .count();
                let total = todos.len();
                let current = todos
                    .iter()
                    .find(|t| t.status == TodoStatus::InProgress)
                    .or_else(|| todos.iter().find(|t| t.status == TodoStatus::Pending))
                    .map(|t| t.content.clone());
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
                    .px_3()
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
                    .child(theme::hud_label("TASK"))
                    .child(
                        div()
                            .font_family(theme::MONO)
                            .text_size(theme::TEXT_LABEL)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::nn_cyan())
                            .child(format!("{done}/{total}")),
                    )
                    .child(theme::segment_bar(done, total))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::TEXT_SMALL)
                            .text_color(theme::nn_dim_ink())
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(current.unwrap_or_default()),
                    )
                    .child(marker_box(if folded { "▸" } else { "▾" }));
                section = section.child(task_line);
                if !folded {
                    for entry in &todos {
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
                        section = section.child(
                            div()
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
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_color(text_color)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(entry.content.clone()),
                                ),
                        );
                    }
                }
                Some(section.into_any_element())
            });

        task_section
    }

    pub(crate) fn ctx_block(&self) -> AnyElement {
        // Design task step 5: the context use lives on the composer's right
        // side — "CTX 47%" with an eight-block bar, amber from 80 %. With no
        // value the bar is empty and the number is a dash.
        let ctx_tokens = self.active_chat().and_then(|chat| chat.state.context_tokens);
        let ctx_percent = ctx_tokens.map(|t| {
            ((t as f64) * 100.0 / (CONTEXT_WINDOW as f64))
                .round()
                .clamp(0.0, 100.0) as usize
        });
        let ctx_color = if ctx_percent.unwrap_or(0) >= 80 {
            theme::nn_amber()
        } else {
            theme::nn_cyan()
        };
        let ctx_filled = ctx_percent.map(|p| (p * 8 + 50) / 100).unwrap_or(0);
        let ctx_block: AnyElement = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .child(theme::hud_label("CTX"))
            .child(
                div()
                    .font_family(theme::MONO)
                    .text_size(theme::TEXT_LABEL)
                    .text_color(ctx_color)
                    .child(match ctx_percent {
                        Some(p) => format!("{p}%"),
                        None => "—".to_string(),
                    }),
            )
            .child(theme::segment_bar_color(ctx_filled, 8, ctx_color))
            .into_any_element();

        ctx_block
    }

    pub(crate) fn composer_card(&self, window: &Window, cx: &mut Context<Self>, weak: WeakEntity<ChatView>, probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>, tokens: &SemanticThemeTokens) -> Div {
        let send_disabled = !self.send_enabled();
        let send_button = if self.active_running() {
            Button::new("send")
                .label("Stop")
                .danger()
        } else {
            Button::new("send")
                .label("Send")
                .primary()
        };
        let send_button = send_button.on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("send".into(), bounds);
            }
        });

        let (folder_control, effort_control) =
            self.folder_and_effort_controls(weak.clone(), tokens);
        // Piece 10 step 6b: one composer card used in both states. The
        // card carries the skin's surfaces — `#081820E0` over the
        // wallpaper, a 10 px rounding, the `--nn-line` edge and the drop
        // shadow (`0 8px 30px #00000066`) — and the edge turns
        // `--nn-cyan` while the textarea has focus (the kit paints no
        // focus band of its own once the appearance is off). Two parts:
        // the textarea on top — the kit turns its own border, background
        // and focus ring off with `appearance(false)` — and a bottom row
        // with the folder and effort controls, a flexible spacer, and
        // Send/Stop.
        let composer_focused = self
            .textarea
            .read(cx)
            .presentation()
            .focus_handle()
            .is_focused(window);
        let composer_border = if composer_focused {
            theme::nn_cyan()
        } else {
            theme::nn_line()
        };
        let task_section = self.task_section(weak.clone(), probe.clone());
        let ctx_block = self.ctx_block();
        let composer_card = div()
            .flex()
            .flex_col()
            .w_full()
            .relative()
            .bg(theme::nn_card())
            .border_1()
            .border_color(composer_border)
            .shadow(vec![BoxShadow::new(
                px(0.),
                px(8.),
                Hsla::from(rgb(0x000000)).alpha(0.4),
            )
            .blur_radius(px(30.))])
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("composer".into(), bounds);
                }
            })
            .when_some(task_section, |this, section| this.child(section))
            .child(
                Textarea::new(&self.textarea)
                    .appearance(false)
                    .px_3()
                    .pt_3(),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .pb_2()
                    .flex_wrap()
                    .child(folder_control)
                    .child(effort_control)
                    .child(div().flex_1())
                    .child(ctx_block)
                    .child(
                        send_button
                            .disabled(send_disabled)
                            .flex_shrink_0()
                            .on_click({
                                let weak = weak.clone();
                                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                    let Some(view) = weak.upgrade() else {
                                        return;
                                    };
                                    view.update(cx, |view, cx| {
                                        if view.active_running() {
                                            view.stop(window, cx);
                                        } else {
                                            let text = view.textarea.read(cx).value().to_string();
                                            view.send(&text, window, cx);
                                        }
                                    });
                                }
                            }),
                    ),
            )
            // Design task step 5: square corners — the cyan HUD corners sit
            // over the 1 px border instead of a rounded radius.
            .child(theme::hud_corners());

        composer_card
    }

    pub(crate) fn queue_card(&self, weak: WeakEntity<ChatView>, probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>, tokens: &SemanticThemeTokens) -> AnyElement {
        // Piece 10 step 7: the queue card sits above the composer. Messages
        // typed while the session runs wait here, in order. Every row is
        // drawn — the index given to send_now and drop_queued is the real
        // queue index — but the card is at most three rows high and the rest
        // scrolls inside it (the same overflow_y_scrollbar the sidebar rows
        // use). Each row carries the queued text, a ghost "Send now" that
        // jumps it to the front and an "x" that drops it. The card carries
        // the composer's surfaces so the two read as one stack.
        let queue_slot: AnyElement = {
            let queue: Vec<String> = self
                .active_chat()
                .map(|chat| chat.queue.clone())
                .unwrap_or_default();
            if queue.is_empty() {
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
                for (index, text) in queue.into_iter().enumerate() {
                    let weak_send = weak.clone();
                    let weak_drop = weak.clone();
                    let text_probe = self.text_probe.clone();
                    let row_text = first_line_preview(&text, 80);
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
                card = card.child(rows);
                card.into_any_element()
            }
        };

        queue_slot
    }

}
