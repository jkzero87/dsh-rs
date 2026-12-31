use super::*;
use gpui_kit::component::SemanticThemeTokens;
use gpui_kit::component::input::Paste as InputPaste;

/// Controls on one row (task): the fixed chrome of the controls row,
/// measured — a dropdown chip is its 20 px of padding (10 px each side,
/// [`theme::DOCK_CHIP_PAD_X`]) plus 24 px of caret and inner gap (the
/// 8 px inner gap and the 16 px caret icon); the model's LED adds 15 px
/// plus 9 px of space; the six controls sit 14 px apart. The two names
/// shrink against this chrome when the row is too narrow.
const ROW_CHIP_PAD_X: f32 = 20.;
const ROW_CHIP_CARET: f32 = 24.;
const ROW_LED: f32 = 24.;
const ROW_GAPS: f32 = 5. * 14.;

impl ChatView {

    /// Attachments task (Juan 2026-12-25): the ✕ of one attachment card
    /// removes only that one — the rest stay, in their order.
    pub(crate) fn remove_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            self.attachments.remove(index);
            cx.notify();
        }
    }

    pub(crate) fn folder_and_effort_controls(
        &self,
        weak: WeakEntity<ChatView>,
        cx: &mut Context<Self>,
        folder_max_w: Option<f32>,
    ) -> (AnyElement, impl IntoElement, AnyElement, AnyElement) {
        // Piece 10 step 6b: the folder and effort controls move into the
        // composer card's bottom row. The folder always shows the folder
        // name (also for the default folder) and keeps a down chevron and
        // a click while the session has no messages — the first prompt
        // records the folder server-side — and becomes a plain label
        // after; the effort dropdown rides every prompt, so a change
        // applies from the next message on. Window task: both cards draw
        // the same controls — folder `#39E58C`, effort in the colour of
        // its value (Rustia, Juan 2026-12-24), permission `#8FD9A8`
        // ("Ask") or `#E8C07A` ("Auto") — with a `#12303A` hover wash at
        // radius 6.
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
        let auto_approve = self
            .active_chat()
            .map(|chat| chat.auto_approve)
            .unwrap_or(false);
        let folder_label: SharedString = folder_name(&folder_path).into();
        let text_probe = self.text_probe.clone();
        let label_probe = folder_label.clone();
        let folder_control: AnyElement = if folder_editable {
            let weak_pick = weak.clone();
            let mut button = Button::new("folder-control")
                // Window task (Juan 2026-12-23): the four controls' text is
                // exactly 15 px. The button's own label ignores the size
                // (a button's text is `text_base`), so the text is a child
                // div at 15 px; the button keeps the label as its name.
                .accessibility_label(folder_label.clone())
                // Controls on one row (task): the name shrinks with an
                // ellipsis when the row is too narrow — the full path
                // stays in the tooltip.
                .child(
                    div()
                        .text_size(px(15.))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .when_some(folder_max_w, |this, w| this.max_w(px(w)))
                        .child(folder_label),
                )
                // Dock-polish task STEP 1: the row's controls all sit at one
                // height (`DOCK_CONTROL_H`).
                .with_size(px(15. / 0.875))
                .h(theme::DOCK_CONTROL_H)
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
                });
            // Window task: plain text, no background of its own — the
            // folder colour as text, `#12303A` on hover.
            button = button
                .custom(
                    ButtonCustomVariant::new(cx)
                        .foreground(theme::dock_control_folder_text())
                        .hover(theme::dock_control_hover_bg()),
                )
                .text_color(theme::dock_control_folder_text())
                .rounded(px(6.))
                // Dock cells task STEP 2: the same 10 px inner padding as
                // the folder chip, High and Send/Stop.
                .px(theme::DOCK_CHIP_PAD_X)
                // Controls on one row (task): the full folder path stays
                // in the tooltip while the name may end with "…".
                .tooltip(folder_path.clone());
            button.into_any_element()
        } else {
            div()
                .id("folder-control")
                .min_w_0()
                .flex_shrink_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                // Controls on one row (fix): the limit sits on the text's
                // own div below, as in the button — the label's 10 px of
                // padding each side stay outside it, so the name keeps
                // its full budget (and still ends with "…" at the
                // smallest width) instead of losing 20 px to the padding.
                .flex()
                .items_center()
                .h(theme::DOCK_CONTROL_H)
                .text_size(px(15.))
                .rounded(px(6.))
                // Dock cells task STEP 2: 10 px inner padding each side, the
                // same as High and Send/Stop.
                .px(theme::DOCK_CHIP_PAD_X)
                // Window task: plain text, `#12303A` on hover.
                .text_color(theme::dock_control_folder_text())
                .hover(|style| style.bg(theme::dock_control_hover_bg()))
                // Controls on one row (task): the full folder path stays
                // in the tooltip while the name may end with "…".
                .tooltip(move |_: &mut Window, cx: &mut App| {
                    let text = folder_path.clone();
                    cx.new(|_| PathTooltip { text }).into()
                })
                .on_prepaint({
                    let text_probe = text_probe.clone();
                    move |_, _, _| {
                        text_probe
                            .borrow_mut()
                            .insert("folder-label".into(), label_probe.to_string());
                    }
                })
                // Controls on one row (fix): the text's own div carries
                // the limit, like the button's label — the padding above
                // stays outside it.
                .child(
                    div()
                        .text_size(px(15.))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .when_some(folder_max_w, |this, w| this.max_w(px(w)))
                        .child(folder_label.clone()),
                )
                // Observed like the sidebar rows: the layout tests read the
                // chip's bounds on the row. Transparent in production.
                .test_support()
                .into_any_element()
        };
        let weak_effort = weak.clone();
        // Rustia: one colour per effort (Juan 2026-12-24) — the button's
        // text and caret take the colour of the current effort and change
        // as soon as it changes; the caret follows the variant's
        // foreground at 0.75 opacity.
        let effort_colour = theme::nn_effort_color(&effort_value);
        let mut effort = Button::new("effort-control")
            // Window task (Juan 2026-12-23): 15 px child div, like the
            // folder control — the button's own label ignores the size.
            .accessibility_label(effort_label(&effort_value))
            .child(div().text_size(px(15.)).child(effort_label(&effort_value)))
            // Dock-polish task STEP 1: one height, like the folder control.
            .with_size(px(15. / 0.875))
            .h(theme::DOCK_CONTROL_H)
            .dropdown_caret(true)
            .flex_shrink_0();
        // The variant goes on the button before the dropdown wraps it.
        // Window task: plain text, no background of its own — the colour
        // of the current effort as text, `#12303A` on hover.
        effort = effort
            .custom(
                ButtonCustomVariant::new(cx)
                    .foreground(effort_colour)
                    .hover(theme::dock_control_hover_bg()),
            )
            .text_color(effort_colour)
            .rounded(px(6.))
            // Dock cells task STEP 2: the same 10 px inner padding as the
            // folder chip and Send/Stop.
            .px(theme::DOCK_CHIP_PAD_X);
        let effort = effort.dropdown_menu(move |menu, _, _| {
            let mut menu = menu;
            for (label, value) in EFFORT_CHOICES {
                let weak_item = weak_effort.clone();
                let value = value.to_string();
                let checked = value == effort_value;
                // Rustia: each choice (Low, High, xHigh) is written in its
                // own colour. The element keeps the check mark, the click
                // and the accessible label of the plain item.
                let colour = theme::nn_effort_color(&value);
                menu = menu.item(
                    PopupMenuItem::element(move |_, _| {
                        div().text_color(colour).child(label.to_string())
                    })
                    .accessibility_label(label)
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
        // The per-session permission selector ("Ask" / "Auto"): built like
        // the effort dropdown just above — same size, height, chip style
        // and menu code. The label shows the session's current choice; the
        // menu carries both, the current one checked.
        let weak_perm = weak.clone();
        let permission_label = if auto_approve { "Auto" } else { "Ask" };
        let mut permission = Button::new("permission-control")
            // Window task (Juan 2026-12-23): 15 px child div, like the
            // folder control — the button's own label ignores the size.
            .accessibility_label(permission_label)
            .child(div().text_size(px(15.)).child(permission_label))
            .with_size(px(15. / 0.875))
            .h(theme::DOCK_CONTROL_H)
            .dropdown_caret(true)
            .flex_shrink_0();
        // Window task: plain text like effort, but its own colour — "Ask"
        // `#8FD9A8`, "Auto" `#E8C07A` — with `#12303A` on hover.
        let perm_text = if auto_approve {
            theme::dock_control_auto_text()
        } else {
            theme::dock_control_ask_text()
        };
        permission = permission
            .custom(
                ButtonCustomVariant::new(cx)
                    .foreground(perm_text)
                    .hover(theme::dock_control_hover_bg()),
            )
            .text_color(perm_text)
            .rounded(px(6.))
            .px(theme::DOCK_CHIP_PAD_X);
        let permission = permission.dropdown_menu(move |menu, _, _| {
            let mut menu = menu;
            for (label, auto) in [("Ask", false), ("Auto", true)] {
                let weak_item = weak_perm.clone();
                let checked = auto == auto_approve;
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .checked(checked)
                        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            if let Some(view) = weak_item.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.set_auto_approve(auto, cx);
                                });
                            }
                        }),
                );
            }
            menu
        });
        // The two-agent switch ("1 agent" / "2 agents"): built like the
        // permission dropdown just above — same size, height, chip style
        // and menu code. The label shows the window's number; the menu
        // carries both, the current one checked. The switch mounts the
        // engines (Juan 2026-12-29): choosing the other number stops what
        // is mounted and starts the new layout. It cannot change while any
        // session runs or waits for an approval — the same rule as the
        // model's stop — then it is dimmed and says a task is running.
        let weak_agents = weak.clone();
        let agents = self.agents;
        let agents_off = self
            .sessions
            .values()
            .any(|chat| chat.running || chat.state.waiting_for_approval());
        // The label stays short ("1" / "2") so the controls row never wraps
        // — the layout tests hold the dock to one row at the narrowest
        // window; the full "1 agent" / "2 agents" live in the menu, the
        // tooltip and the accessibility label. While a task runs, the
        // control is dimmed and carries the line over it.
        let agents_label = if agents == 2 { "2 agents" } else { "1 agent" };
        let agents_short = if agents == 2 { "2" } else { "1" };
        let mut agents_control = Button::new("agents-control")
            .accessibility_label(agents_label)
            .tooltip(agents_label)
            .child(div().text_size(px(15.)).child(agents_short))
            .with_size(px(15. / 0.875))
            .h(theme::DOCK_CONTROL_H)
            .dropdown_caret(true)
            .flex_shrink_0();
        // Window task: plain text like the others, `#12303A` on hover; the
        // dimmed state while a task runs, with the line "A task is running"
        // over the control.
        if agents_off {
            agents_control = agents_control.opacity(0.5).tooltip("A task is running");
        } else {
            agents_control = agents_control.custom(
                ButtonCustomVariant::new(cx)
                    .foreground(theme::nn_cyan())
                    .hover(theme::dock_control_hover_bg()),
            );
        }
        agents_control = agents_control
            .text_color(theme::nn_cyan())
            .rounded(px(6.))
            .px(theme::DOCK_CHIP_PAD_X);
        let agents_control = agents_control.dropdown_menu(move |menu, _, _| {
            let mut menu = menu;
            for (label, count) in [("1 agent", 1u8), ("2 agents", 2)] {
                let weak_item = weak_agents.clone();
                let checked = count == agents;
                let off = agents_off;
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .checked(checked)
                        .disabled(off)
                        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            if let Some(view) = weak_item.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.set_agents(count, cx);
                                });
                            }
                        }),
                );
            }
            menu
        });
        (
            folder_control,
            effort,
            permission.into_any_element(),
            agents_control.into_any_element(),
        )
    }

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
                (
                    todos,
                    chat.todo_folded,
                    chat.state.todos_stale,
                    pieces,
                )
            })
            .and_then(|(todos, folded, stale, pieces)| {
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
                                            .child(entry.content.clone()),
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

    /// Window dock task STEP 2: the composer's three rows as separate
    /// elements — the step line, the text row and the controls row (folder,
    /// effort, model name). New dock step 1/3: in the dock the text row
    /// carries the Send/Stop button at its right end and the controls row
    /// keeps its chips; the start card keeps the button in the controls row.
    /// The empty session's card stacks them with the card's skin; the bottom
    /// dock stacks the same rows without it. Every row keeps its own
    /// padding, so both hosts place them as before.
    pub(crate) fn composer_rows(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        weak: WeakEntity<ChatView>,
        probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        _tokens: &SemanticThemeTokens,
        dock: bool,
    ) -> (Option<AnyElement>, AnyElement, AnyElement) {
        // Window task: both cards draw the same rows — the sunken text box,
        // the chips and the Send/Stop buttons. Neon over darkness (Juan
        // 2026-12-24): the buttons are near-black fills with a 1 px neon
        // edge — Send's fill `#03141B` with the cyan border and arrow,
        // Stop's fill `#16050E` with the magenta border and square; on
        // hover the fill takes the border colour at alpha 0x33.
        let send_disabled = !self.send_enabled();
        // Window task: Send/Stop are 32 x 32 px buttons with radius 8 —
        // Send with the kit's up arrow, Stop with a filled 11 px square —
        // in both cards.
        let send_button = if self.active_running() {
            let mut button = Button::new("send");
            // Stop: fill `#16050E`, 1 px `#FF2E88` border, `#FF2E88`
            // square; hover paints the border colour at 0x33 (theme.rs).
            button = button
                .custom(
                    ButtonCustomVariant::new(cx)
                        .color(theme::nn_magenta())
                        .foreground(theme::nn_magenta())
                        .hover(theme::dock_stop_hover_bg())
                        .active(theme::dock_stop_hover_bg()),
                )
                .bg(theme::dock_stop_bg())
                .border_1()
                .border_color(theme::nn_magenta())
                .text_color(theme::nn_magenta())
                .rounded(px(8.))
                .w(px(32.))
                .h(px(32.))
                .child(div().w(px(11.)).h(px(11.)).bg(theme::nn_magenta()))
                .when(send_disabled, |this| this.opacity(0.5));
            button
        } else {
            let mut button = Button::new("send");
            // Send: fill `#03141B`, 1 px `#22E4F2` border, the kit's up
            // arrow in `#22E4F2`; hover paints the border colour at 0x33
            // (theme.rs).
            button = button
                .custom(
                    ButtonCustomVariant::new(cx)
                        .color(theme::nn_cyan())
                        .foreground(theme::nn_cyan())
                        .hover(theme::dock_send_hover_bg())
                        .active(theme::dock_send_hover_bg()),
                )
                .bg(theme::dock_send_bg())
                .border_1()
                .border_color(theme::nn_cyan())
                .text_color(theme::nn_cyan())
                .rounded(px(8.))
                .icon(IconName::ArrowUp)
                .w(px(32.))
                .h(px(32.))
                .when(send_disabled, |this| this.opacity(0.5));
            button
        };
        let send_button = send_button.on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("send".into(), bounds);
            }
        });

        let task_line = self.task_section(weak.clone(), probe.clone(), dock);
        // Model control task (Juan 2026-12-24): the model's state and its
        // control live in the text box's row. The plain model name becomes a
        // dropdown like effort and permission — the same height, padding and
        // chevron, a round dot of 13 px, then the text — from which the model
        // is started and stopped. The menu follows the real model state,
        // also with a failure (Juan 2026-12-25): the stop while the model
        // is up, the two engines otherwise — a failed start or stop no
        // longer locks the menu into the two starts. The tooltip carries
        // the full name, the engine and the address when the model is up,
        // or the error when the last action failed. While a start or a
        // stop is under way there is no menu — the control is just the state.
        let model_state = self.title_status.as_ref().map(|status| &status.model);
        let any_session_running = self
            .sessions
            .values()
            .any(|chat| chat.running);
        // The control's text, colour and dot, for every state.
        let (model_text, model_colour, model_dot, model_tooltip) = match &self.model_action {
            Some(ModelAction::Starting(_, started)) => (
                format!("Starting… {} s", started.elapsed().as_secs()),
                theme::nn_amber(),
                true,
                None,
            ),
            Some(ModelAction::Stopping) => (
                "Stopping…".to_string(),
                theme::nn_amber(),
                true,
                None,
            ),
            // A failure says which action failed (Juan 2026-12-25); the
            // tooltip keeps the error.
            Some(ModelAction::Failed { kind, error, .. }) => (
                match kind {
                    FailedKind::Start => "Could not start",
                    FailedKind::Stop => "Could not stop",
                }
                .to_string(),
                theme::nn_gpu_hot(),
                true,
                Some(error.clone()),
            ),
            None => match model_state {
                None => (
                    model_control::short_model_name(MODEL),
                    theme::dock_control_model_text(),
                    false,
                    // Controls on one row (task): the name may end with
                    // "…" — the full model name stays in the tooltip.
                    Some(MODEL.to_string()),
                ),
                Some(title_status::ModelState::Off) => (
                    "Model off".to_string(),
                    theme::nn_gpu_hot(),
                    true,
                    None,
                ),
                Some(title_status::ModelState::NotAnswering) => (
                    "Not answering".to_string(),
                    theme::nn_amber(),
                    true,
                    None,
                ),
                Some(title_status::ModelState::Up { model, engine }) => (
                    format!(
                        "{} · {}",
                        model_control::short_model_name(model),
                        engine
                    ),
                    if model == MODEL {
                        theme::dock_control_model_text()
                    } else {
                        theme::nn_amber()
                    },
                    true,
                    Some(format!("{model}\n{engine}\n127.0.0.1:8094")),
                ),
            },
        };
        // The dot's own colour: `nn_model_up` when the right model is up;
        // in every other state it is the colour of the text.
        let model_dot_colour = if self.model_action.is_none()
            && matches!(
                model_state,
                Some(title_status::ModelState::Up { model, .. }) if model == MODEL
            ) {
            theme::nn_model_up()
        } else {
            model_colour
        };
        // Controls on one row (task): the row never wraps. When the width
        // is not enough the folder name shrinks first — ending with "…" —
        // and then the model name; every other control keeps its full
        // width, never cut and never overlapping. The budget is the row's
        // last frame width (the `chips-row` probe) against the controls'
        // shaped widths: the fixed chrome measured in [`ROW_CHIP_PAD_X`]
        // and friends, and the text system's shaping of the names at
        // their 15 px. The first frame has no probe yet: the names draw
        // full until the row's width lands.
        let row_width: Option<f32> = probe
            .borrow()
            .get("chips-row")
            .map(|bounds| f32::from(bounds.size.width));
        let text_style = window.text_style();
        let shaped_width = |text: &str| -> f32 {
            let run = TextRun {
                len: text.len(),
                font: text_style.font(),
                color: Hsla::transparent_black(),
                ..Default::default()
            };
            f32::from(
                window
                    .text_system()
                    .layout_line(text, px(15.), &[run], None)
                    .width,
            )
        };
        // The same values the four fixed controls draw: the folder name,
        // the effort label, the permission label and the agents digit.
        let folder_path = self
            .active_chat()
            .and_then(|chat| chat.folder.clone())
            .unwrap_or_else(|| self.cwd.clone());
        let folder_editable = self
            .active_chat()
            .is_some_and(|chat| chat.state.items.is_empty());
        let effort_value = self
            .active_chat()
            .map(|chat| chat.effort.clone())
            .unwrap_or_else(|| self.default_effort.clone());
        let permission_label = if self
            .active_chat()
            .map(|chat| chat.auto_approve)
            .unwrap_or(false)
        {
            "Auto"
        } else {
            "Ask"
        };
        let agents_short = if self.agents == 2 { "2" } else { "1" };
        let fixed_width = shaped_width("+ Attach") + ROW_CHIP_PAD_X
            + shaped_width(&effort_label(&effort_value)) + ROW_CHIP_PAD_X + ROW_CHIP_CARET
            + shaped_width(permission_label) + ROW_CHIP_PAD_X + ROW_CHIP_CARET
            + shaped_width(agents_short) + ROW_CHIP_PAD_X + ROW_CHIP_CARET
            + ROW_GAPS;
        // The model control shows the model name (idle, up) or a state
        // label (starting, stopping, off, not answering, failed): only the
        // name shrinks; a state label keeps its width and joins the fixed
        // side of the budget.
        let model_is_name = self.model_action.is_none()
            && matches!(model_state, None | Some(title_status::ModelState::Up { .. }));
        let model_text_width = shaped_width(&model_text);
        let model_fixed_width = if model_is_name {
            0.
        } else if matches!(
            self.model_action,
            Some(ModelAction::Starting(..)) | Some(ModelAction::Stopping)
        ) {
            // The plain state div: the padding and the LED, no caret.
            model_text_width + ROW_CHIP_PAD_X + if model_dot { ROW_LED } else { 0. }
        } else {
            // The dropdown button with a state label: padding, caret, LED.
            model_text_width + ROW_CHIP_PAD_X + ROW_CHIP_CARET
                + if model_dot { ROW_LED } else { 0. }
        };
        let folder_chrome = if folder_editable {
            ROW_CHIP_PAD_X + ROW_CHIP_CARET
        } else {
            ROW_CHIP_PAD_X
        };
        let folder_text_width = shaped_width(&folder_name(&folder_path));
        let model_name_width = model_text_width
            + ROW_CHIP_PAD_X
            + ROW_CHIP_CARET
            + if model_dot { ROW_LED } else { 0. };
        let ellipsis_width = shaped_width("…");
        let (mut folder_max_w, mut model_max_w): (Option<f32>, Option<f32>) = (None, None);
        if let Some(row_w) = row_width {
            let room = row_w - fixed_width - model_fixed_width;
            let other = if model_is_name { model_name_width } else { 0. };
            if folder_chrome + folder_text_width + other > room {
                // The folder name shrinks first, down to the ellipsis.
                let folder_w = (room - other - folder_chrome)
                    .max(ellipsis_width)
                    .min(folder_text_width);
                folder_max_w = Some(folder_w);
                if model_is_name && folder_w + other + folder_chrome > room {
                    // Still not enough: the model name shrinks too.
                    model_max_w = Some(
                        (room - folder_w - folder_chrome - (model_name_width - model_text_width))
                            .max(ellipsis_width)
                            .min(model_text_width),
                    );
                }
            }
        }
        let (folder_control, effort_control, permission_control, agents_control) =
            self.folder_and_effort_controls(weak.clone(), cx, folder_max_w);
        let model_name: AnyElement = if matches!(
            self.model_action,
            Some(ModelAction::Starting(..)) | Some(ModelAction::Stopping)
        ) {
            // Starting or stopping: no menu — the control is just the state.
            let mut control = div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .flex()
                .items_center()
                .h(theme::DOCK_CONTROL_H)
                .text_size(px(15.))
                .rounded(px(6.))
                .px(theme::DOCK_CHIP_PAD_X)
                .text_color(model_colour)
                .hover(|style| style.bg(theme::dock_control_hover_bg()));
            control = control.when(model_dot, |this| {
                this.child(model_status_dot(model_dot_colour))
            });
            control.child(model_text).into_any_element()
        } else {
            // The dropdown: start or stop the model.
            let weak_menu = weak.clone();
            // The menu follows the real state, also with a failure (Juan
            // 2026-12-25): up offers the stop — with today's disabled
            // rule — anything else offers the two starts.
            let menu_stop = matches!(model_state, Some(title_status::ModelState::Up { .. }));
            let stop_disabled = any_session_running;
            // The layout tests read the control's text from here, like
            // the folder control's label (Juan 2026-12-25).
            let text_probe = self.text_probe.clone();
            let probe_text = model_text.clone();
            let mut model_button = Button::new("model-control")
                .accessibility_label(model_text.clone())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .text_size(px(15.))
                        .when(model_dot, |this| {
                            this.child(model_status_dot(model_dot_colour))
                        })
                        .on_prepaint({
                            let text_probe = text_probe.clone();
                            move |_, _, _| {
                                text_probe
                                    .borrow_mut()
                                    .insert("model-label".into(), probe_text.clone());
                            }
                        })
                        // Controls on one row (task): the name shrinks with
                        // an ellipsis when the row is too narrow — the full
                        // name stays in the tooltip.
                        .child(
                            div()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .when_some(model_max_w, |this, w| this.max_w(px(w)))
                                .child(model_text),
                        ),
                )
                .with_size(px(15. / 0.875))
                .h(theme::DOCK_CONTROL_H)
                .dropdown_caret(true)
                .flex_shrink_0();
            model_button = model_button
                .custom(
                    ButtonCustomVariant::new(cx)
                        .foreground(model_colour)
                        .hover(theme::dock_control_hover_bg()),
                )
                .text_color(model_colour)
                .rounded(px(6.))
                .px(theme::DOCK_CHIP_PAD_X);
            let model_button = match model_tooltip {
                Some(tip) => model_button.tooltip(tip),
                None => model_button,
            };
            model_button
                .dropdown_menu(move |menu, _, _| {
                    let mut menu = menu;
                    if menu_stop {
                        let label = if stop_disabled {
                            "Stop the model (a task is running)"
                        } else {
                            "Stop the model"
                        };
                        let weak_item = weak_menu.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .disabled(stop_disabled)
                                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    if let Some(view) = weak_item.upgrade() {
                                        view.update(cx, |view, cx| {
                                            view.stop_model(cx);
                                        });
                                    }
                                }),
                        );
                    } else {
                        // "Start Rust engine" (Juan 2026-12-29): it mounts
                        // the layout of the number shown — the switch's
                        // change. Basalt stays as it is.
                        let label = format!("Start {}", model_control::Engine::Rust.label());
                        let weak_item = weak_menu.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label).on_click(
                                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    if let Some(view) = weak_item.upgrade() {
                                        view.update(cx, |view, cx| {
                                            view.start_rust_layout(cx);
                                        });
                                    }
                                },
                            ),
                        );
                        let label = format!("Start {}", model_control::Engine::Basalt.label());
                        let weak_item = weak_menu.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label).on_click(
                                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    if let Some(view) = weak_item.upgrade() {
                                        view.update(cx, |view, cx| {
                                            view.start_model(model_control::Engine::Basalt, cx);
                                        });
                                    }
                                },
                            ),
                        );
                    }
                    menu
                })
                .into_any_element()
        };
        // Window dock card task: the text box loses its own background,
        // border, radius and shadow — New dock step 1/3: the dock's card is
        // gone too; the box draws bare, the focus is the 1 px line the dock
        // draws under the text row. Point 2 of the same task:
        // the textarea carries no placeholder of its own; the hint drawn
        // over the wrapper below shows while the box is empty.
        // Centred card task (Juan 2026-12-25): the start card's text box
        // keeps 20 px of padding right and 14 px above and below; its
        // hint no longer starts at the left — it centres in the box both
        // ways like the dock's. New dock step 1/3: the dock's box keeps
        // 12 px of padding right and 6 px above and below.
        // Window task (Juan 2026-12-23): the cursor starts in the centre
        // and the text grows from the centre while Juan types, in both
        // cards. The kit cannot do it — `set_text_align` does nothing on
        // a multi-line Textarea — so the centring is the textarea's left
        // padding: half the box minus the text, never under the card's
        // own padding — 12 px in the dock, 20 px in the start card; the
        // right padding stays the card's own, so the text never wraps
        // early. A value with a line break, or text wider than the box
        // minus the two paddings, falls back to the card's left padding.
        // The box width is the text box wrapper's last frame width (12 px
        // before the first frame); the text is shaped with the window's
        // text system in the font and size the textarea draws.
        let textarea_value = self.textarea.read(cx).value().to_string();
        let composer_focused = self
            .textarea
            .read(cx)
            .presentation()
            .focus_handle()
            .is_focused(window);
        let box_width = probe
            .borrow()
            .get("text-box")
            .map(|bounds| bounds.size.width)
            .unwrap_or(px(12.));
        // The centring's floor and fallback: the card's own padding —
        // 12 px in the dock, 20 px in the start card.
        let base_pad = if dock { px(12.) } else { px(20.) };
        let left_padding = if textarea_value.contains('\n') {
            base_pad
        } else {
            let text_width = if textarea_value.is_empty() {
                px(0.)
            } else {
                let style = window.text_style();
                let run = TextRun {
                    len: textarea_value.len(),
                    font: style.font(),
                    color: Hsla::transparent_black(),
                    ..Default::default()
                };
                window
                    .text_system()
                    .layout_line(
                        textarea_value.as_str(),
                        style.font_size.to_pixels(window.rem_size()),
                        &[run],
                        None,
                    )
                    .width
            };
            if text_width > box_width - px(2. * f32::from(base_pad)) {
                base_pad
            } else {
                px(
                    ((f32::from(box_width) - f32::from(text_width)) / 2.)
                        .max(f32::from(base_pad)),
                )
            }
        };
        let text_box = Textarea::new(&self.textarea)
            .appearance(false)
            // Both cards centre the cursor and a single line of text with
            // the same left padding; the right padding stays the card's
            // own — 12 px in the dock, 20 px in the start card. New dock
            // step 1/3: the dock's box keeps 6 px above and below; the
            // start card keeps 14 px above and below.
            .when(dock, |t| t.px_3().py(px(6.)).pl(left_padding))
            .when(!dock, |t| t.px(px(20.)).py(px(14.)).pl(left_padding))
            .into_any_element();
        // Attachments task (Juan 2026-12-25): the text box's attachments
        // draw as cards above the text, inside the box, at the left —
        // 20 px of space to the left and right and 14 px on top. An image
        // is a 64 px thumbnail, a file a chip with its name and the full
        // path in the tooltip; each has a ✕ that removes only that one.
        // They wrap when they do not fit. The hint and the text stay
        // centred in the space below the cards. The row's bounds go in
        // the probe as `attachments-row` so the layout tests can check
        // the cards stay inside the box.
        let attachments_row = if self.attachments.is_empty() {
            None
        } else {
            let mut row = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .px(px(20.))
                .pt(px(14.))
                .pb(px(8.))
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("attachments-row".into(), bounds);
                    }
                });
            for (index, attachment) in self.attachments.iter().enumerate() {
                row = row.child(attachment_card(index, attachment, weak.clone()));
            }
            Some(row.into_any_element())
        };
        // "@" file mentions and "/" commands (window task STEP 3/4): a
        // relative wrapper around the text box. The popup is drawn above it.
        // Tab and Up/Down/Escape are captured on the wrapper, so while the
        // popup is open they move the selection, accept a row and close it —
        // none of them reach the text box. Enter is not captured here: the
        // text box emits PressEnter, and the view's subscription accepts the
        // selected row while the popup is open (main.rs) instead of sending.
        // With the popup closed these handlers do nothing and the keys behave
        // as before.
        // The wide-dock task: in the two-agent wide dock the text box takes
        // less — one line when empty, growing with the text as in the
        // one-agent dock. The height it gives back goes to the CONTEXT cell
        // (strip.rs `pair_context_*`), and the dock keeps its 216 px.
        let text_box = div()
            .relative()
            // New dock step 1/3: in the dock the text row carries the
            // Send/Stop button at its right end — the text box takes the
            // rest of the row (flex_1, min_w_0). The start card keeps the
            // text box at the full width.
            .when(dock, |this| this.flex_1().min_w_0())
            .when(!dock, |this| this.w_full())
            // Window task (Juan 2026-12-23): the wrapper's bounds feed the
            // centred cursor's left padding above — the box width of the
            // last frame, like the other probes. Centred card task
            // (Juan 2026-12-25): the computed left padding goes in too, as
            // a zero-size bounds at the text's left edge — the layout
            // tests read it to check the centring of the typed text.
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("text-box".into(), bounds);
                    probe.borrow_mut().insert(
                        "textarea-left".into(),
                        Bounds::new(
                            Point::new(left_padding, px(0.)),
                            Size::new(px(0.), px(0.)),
                        ),
                    );
                }
            })
            .capture_action({
                let weak = weak.clone();
                move |_: &MoveDown, _window: &mut Window, cx: &mut App| {
                    let Some(view) = weak.upgrade() else {
                        return;
                    };
                    let open = view.read(cx).popup.is_open();
                    if open {
                        view.update(cx, |view, cx| view.popup_move(1, cx));
                        cx.stop_propagation();
                    }
                }
            })
            .capture_action({
                let weak = weak.clone();
                move |_: &MoveUp, _window: &mut Window, cx: &mut App| {
                    let Some(view) = weak.upgrade() else {
                        return;
                    };
                    let open = view.read(cx).popup.is_open();
                    if open {
                        view.update(cx, |view, cx| view.popup_move(-1, cx));
                        cx.stop_propagation();
                    }
                }
            })
            .capture_action({
                let weak = weak.clone();
                move |_: &InputEscape, _window: &mut Window, cx: &mut App| {
                    let Some(view) = weak.upgrade() else {
                        return;
                    };
                    let open = view.read(cx).popup.is_open();
                    if open {
                        view.update(cx, |view, cx| view.popup_close(cx));
                        cx.stop_propagation();
                    }
                }
            })
            .capture_action({
                let weak = weak.clone();
                move |_: &IndentInline, window: &mut Window, cx: &mut App| {
                    let Some(view) = weak.upgrade() else {
                        return;
                    };
                    let show = view.read(cx).popup.is_open()
                        && !view.read(cx).popup.items.is_empty();
                    if show {
                        view.update(cx, |view, cx| view.accept_popup(window, cx));
                        cx.stop_propagation();
                    }
                }
            })
            // Attachments task (Juan 2026-12-25): Ctrl+V of a clipboard
            // image saves its bytes to the images folder and the image
            // becomes an attachment card beside the text — the text box
            // stays clean, no marker in it; any other paste falls through
            // untouched, so text pastes as before.
            .capture_action({
                let weak = weak.clone();
                move |_: &InputPaste, _window: &mut Window, cx: &mut App| {
                    let Some(view) = weak.upgrade() else {
                        return;
                    };
                    let Some(item) = cx.read_from_clipboard() else {
                        return;
                    };
                    let Some(image) = item.entries().iter().find_map(|entry| match entry {
                        ClipboardEntry::Image(image) => Some(image),
                        _ => None,
                    }) else {
                        return;
                    };
                    let ext = match image.format {
                        ImageFormat::Png => "png",
                        ImageFormat::Jpeg => "jpg",
                        ImageFormat::Webp => "webp",
                        ImageFormat::Gif => "gif",
                        _ => return,
                    };
                    match save_pasted_image(&image.bytes, ext) {
                        Ok(name) => {
                            let Some(dir) = crate::images::images_dir() else {
                                view.update(cx, |view, cx| {
                                    if let Some(chat) = view.active_chat_mut() {
                                        chat.notice = Some(
                                            "Could not save the image: no images folder".into(),
                                        );
                                    }
                                    cx.notify();
                                });
                                cx.stop_propagation();
                                return;
                            };
                            view.update(cx, |view, cx| {
                                view.attachments
                                    .push(attachments::Attachment::Image(dir.join(name)));
                                cx.notify();
                            });
                        }
                        Err(error) => {
                            view.update(cx, |view, cx| {
                                if let Some(chat) = view.active_chat_mut() {
                                    chat.notice =
                                        Some(format!("Could not save the image: {error}"));
                                }
                                cx.notify();
                            });
                        }
                    }
                    cx.stop_propagation();
                }
            })
            .when_some(attachments_row, |this, row| this.child(row))
            // Attachments task: the hint centres over the text box only —
            // the space below the attachment cards — so it lives in an
            // inner relative div that wraps the text box.
            // Window dock card task point 2: while the box is empty the hint
            // draws over it — dim ink at 0.6, 15 px. No mouse listeners, so
            // a click still focuses the text box; the first character makes
            // it go away. Window task (Juan 2026-12-23): the hint draws in
            // both cards while the box is empty and unfocused; with focus
            // the cursor shows instead, centred on the hint's place.
            // Centred card task (Juan 2026-12-25): the hint centres in the
            // text box both ways in both cards — the start card's hint no
            // longer starts at the left; the dock keeps the centred hint
            // it always had. The hint's text bounds go in the probe as
            // `hint` so the layout tests can measure the centring.
            .child(
                div()
                    .relative()
                    .child(text_box)
                    .when(textarea_value.is_empty() && !composer_focused, |this| {
                        let probe_hint = probe.clone();
                        let hint = div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .on_prepaint(move |bounds, _, _| {
                                        probe_hint
                                            .borrow_mut()
                                            .insert("hint".into(), bounds);
                                    })
                                    .text_size(px(15.))
                                    .text_color(theme::nn_dim_ink().alpha(0.6))
                                    .child("Ask something…  (Enter sends, Shift+Enter newline)"),
                            );
                        this.child(hint)
                    })
                    .into_any_element(),
            )
            .children(self.popup_element(weak.clone()))
            .into_any_element();
        let weak_attach = weak.clone();
        // Attach-button task (Juan 2026-12-25): the button that opens the
        // file picker wears the same chip as the folder and effort
        // controls — "+ Attach" text at 15 px in a child div (the button's
        // own label ignores the size, so the text is the child div and the
        // button keeps the name as its accessibility label), one height
        // (`DOCK_CONTROL_H`), the same `#12303A` hover wash at radius 6 and
        // `nn_cyan` text. The click does what it always did.
        let mut attach = Button::new("attach-files")
            .accessibility_label("Attach files")
            .child(div().text_size(px(15.)).child("+ Attach"))
            .with_size(px(15. / 0.875))
            .h(theme::DOCK_CONTROL_H)
            .flex_shrink_0()
            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(view) = weak_attach.upgrade() {
                    view.update(cx, |view, cx| {
                        view.attach_files_prompt(cx);
                    });
                }
            });
        attach = attach
            .custom(
                ButtonCustomVariant::new(cx)
                    .foreground(theme::nn_cyan())
                    .hover(theme::dock_control_hover_bg()),
            )
            .text_color(theme::nn_cyan())
            .rounded(px(6.))
            .px(theme::DOCK_CHIP_PAD_X)
            .tooltip("Attach files or images for the agent to read. You can also drop them on the chat, or paste an image with Ctrl+V.");
        // New dock step 1/3: in the dock the Send/Stop button leaves the
        // controls row — it stands at the right end of the text row, below.
        // The start card keeps it in the controls row, as it always was.
        let send_click = {
            let weak = weak.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let Some(view) = weak.upgrade() else {
                    return;
                };
                view.update(cx, |view, cx| {
                    if view.active_running() {
                        view.stop(window, cx);
                    } else {
                        // Attachments task: the button sends the
                        // box's text with the attachments'
                        // markers — the stored form.
                        let text = view.composer_stored(cx);
                        view.send(&text, window, cx);
                    }
                });
            }
        };
        // The 2026-12-26 design task: "Send now" — while a turn runs and
        // the composer has text or attachments, a second button stands at
        // the left of Stop, 8 px apart, with Send's colours. Its click
        // notes the length of the active session's queue, calls the same
        // `send` Enter calls, and only if the queue grew by one calls
        // `send_now` with the last index: the 2026-12-26 task — the message
        // joins the running task at its next step (`session/steer`),
        // without cutting it; the turn is NOT interrupted. A slash command
        // or a warning leaves the queue as it was, so they join nothing.
        // With an empty box the button is not there; it appears and goes
        // away as the user types (the textarea's Change notifies the view).
        let send_now_click = {
            let weak = weak.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let Some(view) = weak.upgrade() else {
                    return;
                };
                view.update(cx, |view, cx| {
                    view.send_now_from_composer(window, cx);
                });
            }
        };
        let send_now_button: Option<Button> =
            if self.active_running()
                && !self.composer_stored(cx).trim().is_empty()
                && self.agents != 2
            {
                let button = Button::new("send-now")
                    .label("Send now")
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .color(theme::nn_cyan())
                            .foreground(theme::nn_cyan())
                            .hover(theme::dock_send_hover_bg())
                            .active(theme::dock_send_hover_bg()),
                    )
                    .bg(theme::dock_send_bg())
                    .border_1()
                    .border_color(theme::nn_cyan())
                    .text_color(theme::nn_cyan())
                    .rounded(px(8.))
                    .h(px(32.))
                    .on_click(send_now_click)
                    .tooltip(
                        "Joins the task at its next step, without cutting it. Enter waits for the end; Stop cuts.",
                    );
                Some(button)
            } else {
                None
            };
        // The two buttons stand together — "Send now" at the left of Stop,
        // 8 px apart, or Stop alone when there is no "Send now".
        let button_pair = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .flex_shrink_0()
            .children(send_now_button)
            .child(
                send_button
                    .disabled(send_disabled)
                    .flex_shrink_0()
                    .on_click(send_click),
            );
        // Window task (Juan 2026-12-23): the chips live in one inner div.
        // Controls on one row (task): the row never wraps — when the width
        // is not enough the folder name shrinks first (ending with "…") and
        // then the model name (the budget computed above), never the other
        // controls. The row's own width feeds the budget of the next frame.
        let chips_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(14.))
            .flex_1()
            .min_w_0()
            .on_prepaint({
                let probe = probe.clone();
                // Controls on one row (fix): the width the budget used
                // this frame — the probe's last value. When the measured
                // width differs from it (a window resize, the file panel
                // opening or closing) ask for one more frame so the row
                // settles on the new width; equal widths ask nothing, so
                // a still row never redraws.
                let used_w = row_width;
                let weak_settle = weak.clone();
                move |bounds, window, _| {
                    let w = f32::from(bounds.size.width);
                    probe.borrow_mut().insert("chips-row".into(), bounds);
                    if used_w.is_none_or(|w0| (w0 - w).abs() > 0.5) {
                        window.on_next_frame(move |_, cx| {
                            if let Some(view) = weak_settle.upgrade() {
                                view.update(cx, |_, cx| cx.notify());
                            }
                        });
                    }
                }
            })
            // Attachments task part 2 (Juan 2026-12-25): the attach
            // button at the start of the controls row opens the file
            // picker — files only, several allowed. Attach-button
            // task: it wears the chip style built above.
            .child(attach.into_any_element())
            .child(folder_control)
            .child(effort_control)
            .child(permission_control)
            .child(agents_control)
            .child(model_name);
        // New dock step 1/3: one match builds both rows, so the Send/Stop
        // button and its click handler move exactly once. In the dock the
        // text row carries the button at its right end and the controls row
        // keeps its chips; the start card keeps the button in the controls
        // row, as it always was.
        let (controls_row, text_row): (AnyElement, AnyElement) = if dock {
            (
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    // Window task: the controls sit 14 px apart in both cards.
                    .gap(px(14.))
                    // Dock cells task STEP 2: in the dock the chips start on the same
                    // vertical line as the text box's left border, so the row carries
                    // no horizontal padding of its own; the empty card keeps its 12 px.
                    .px_3()
                    // New dock step 1/3: 6 px above the row and 8 px below it —
                    // the old card's 10 px bottom margin is gone.
                    .pt(px(6.))
                    .pb(px(8.))
                    .child(chips_row)
                    .into_any_element(),
                // New dock step 1/3: the text row — the text box (flex_1)
                // and, at its right end, the Send/Stop button, which leaves
                // the controls row.
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(14.))
                    .child(text_box)
                    .child(button_pair)
                    .into_any_element(),
            )
        } else {
            (
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    // Window task: the controls sit 14 px apart in both cards.
                    .gap(px(14.))
                    // Dock cells task STEP 2: in the dock the chips start on the same
                    // vertical line as the text box's left border, so the row carries
                    // no horizontal padding of its own; the empty card keeps its 12 px.
                    .px_3()
                    // Dock-polish task STEP 1: 10 px of space above and below the
                    // row; every control sits at the same height, vertically
                    // centred by the row's `items_center`.
                    .py(theme::DOCK_CONTROL_GAP)
                    // Window task (Juan 2026-12-23): the Send/Stop button is the
                    // row's second child, fixed at the right end of the same line.
                    // New dock step 1/3: the dock keeps it out of this row — it
                    // stands at the right end of the text row.
                    .child(chips_row)
                    .child(button_pair)
                    .into_any_element(),
                text_box,
            )
        };
        (task_line, text_row, controls_row)
    }

    /// The `@`/`/` popup drawn above the text box, or `None` when it is closed
    /// or has no rows. Each row: the file name (or the command word) in ink —
    /// the matched letters in cyan — with the folder (or the description) in
    /// muted type at the right edge. The selected row carries the cyan wash and
    /// a click accepts that row.
    fn popup_element(&self, weak: WeakEntity<ChatView>) -> Option<AnyElement> {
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

    pub(crate) fn composer_card(&self, window: &Window, cx: &mut Context<Self>, weak: WeakEntity<ChatView>, probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>, _tokens: &SemanticThemeTokens) -> Div {
        // Piece 10 step 6b: one composer card used in both states. Rustia
        // (Juan 2026-12-24): the empty session's card is the start card —
        // `#02060A` at alpha `0xEB` over the wallpaper, radius 16 with no
        // HUD corners, the `#124752` edge and the drop shadow
        // (`0 8px 30px #00000066`); while the textarea has focus the edge
        // turns `#22E4F2` at alpha `0xB3` and the card also carries a
        // `#22E4F2` `0x2E` shadow of 14 px blur over the black one (the
        // kit paints no focus band of its own once the appearance is
        // off). Window dock task STEP 2: the session with messages draws
        // the same rows in the bottom dock with its own card.
        let (task_line, text_box, controls_row) =
            self.composer_rows(window, cx, weak.clone(), probe.clone(), _tokens, false);
        let composer_focused = self
            .textarea
            .read(cx)
            .presentation()
            .focus_handle()
            .is_focused(window);
        let composer_border = if composer_focused {
            theme::nn_start_card_focus_border()
        } else {
            theme::nn_start_card_border()
        };
        let mut shadows = vec![BoxShadow::new(
            px(0.),
            px(8.),
            Hsla::from(rgb(0x000000)).alpha(0.4),
        )
        .blur_radius(px(30.))];
        if composer_focused {
            shadows.push(
                BoxShadow::new(px(0.), px(0.), theme::nn_start_card_focus_glow())
                    .blur_radius(px(14.)),
            );
        }
        let composer_card = div()
            .flex()
            .flex_col()
            .w_full()
            .relative()
            .bg(theme::nn_start_card_bg())
            .border_1()
            .border_color(composer_border)
            .shadow(shadows)
            .rounded(px(16.))
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("composer".into(), bounds);
                }
            })
            .when_some(task_line, |this, section| this.child(section))
            .child(text_box)
            .child(controls_row);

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

/// The model control's state dot, shared by the dropdown and the plain
/// (Starting/Stopping) form: a lit LED — 15 px, fully round, no shrink,
/// 9 px of space after it, and 1 px down. The body carries a near and a
/// far glow outside it and two inset dark rims (all round, plus one on
/// the bottom only); a bright 5 px centre sits inside at left 5, top 4.
/// Every shade keeps `colour`'s hue and saturation and sets only the
/// lightness `l` and the alpha `a`. The blurs are GPUI's, where the
/// radius is the sigma — they are not doubled.
///
/// The 2026-12-26 task: the body lives in [`led`] so the SPEED cell's
/// lamp reuses the very same LED with another colour; the model control
/// passes [`GLOW_BASE`] and the flow flags.
fn model_status_dot(colour: Hsla) -> AnyElement {
    led(colour, GLOW_BASE, true).into_any_element()
}

/// The lamp's steady glow — the model control's own glow, alpha 0.60
/// near and 0.35 far. The beat raises it to [`GLOW_BEAT`] for 600 ms
/// after every answer (the 2026-12-26 task).
pub(crate) const GLOW_BASE: f32 = 1.0;
/// The lamp's glow during the 600 ms beat after an answer: both glow
/// alphas double (clamped at 1), so the lamp visibly beats.
pub(crate) const GLOW_BEAT: f32 = 2.0;

/// The lit LED body, shared by the model control's dot and the SPEED
/// cell's lamp (the 2026-12-26 task): `glow` scales the two glow alphas
/// ([`GLOW_BASE`] is the model control's own); `flow` keeps the model
/// control's 9 px right space and 1 px down shift — the lamp is placed
/// by its own container and passes `false`.
pub(crate) fn led(colour: Hsla, glow: f32, flow: bool) -> Div {
    // The dark rim shade: `colour`'s hue and saturation at l 0.10, opaque.
    let dark = Hsla {
        h: colour.h,
        s: colour.s,
        l: 0.10,
        a: 1.0,
    };
    let mut dot = div()
        .w(px(15.))
        .h(px(15.))
        .rounded_full()
        .bg(Hsla {
            h: colour.h,
            s: colour.s,
            l: 0.50,
            a: colour.a,
        })
        .flex_shrink_0()
        .relative()
        .shadow(vec![
            // The near glow.
            BoxShadow::new(
                px(0.),
                px(0.),
                colour.alpha((0.60 * glow).min(1.0)),
            )
            .blur_radius(px(2.)),
            // The far glow.
            BoxShadow::new(
                px(0.),
                px(0.),
                colour.alpha((0.35 * glow).min(1.0)),
            )
            .blur_radius(px(6.))
            .spread_radius(px(1.)),
            // The dark rim, inset.
            BoxShadow::new(px(0.), px(0.), dark)
                .blur_radius(px(2.5))
                .spread_radius(px(2.))
                .inset(),
            // The dark bottom, inset: the -2 px y offset puts the shade on the bottom.
            BoxShadow::new(px(0.), px(-2.), dark)
                .blur_radius(px(2.))
                .inset(),
        ]);
    if flow {
        dot = dot.mr(px(9.)).top(px(1.));
    }
    dot.child(
        // The bright centre.
        div()
            .absolute()
            .left(px(5.))
            .top(px(4.))
            .w(px(5.))
            .h(px(5.))
            .rounded_full()
            .bg(Hsla {
                h: colour.h,
                s: colour.s,
                l: 0.96,
                a: colour.a,
            })
            .shadow(vec![BoxShadow::new(
                px(0.),
                px(0.),
                Hsla {
                    h: colour.h,
                    s: colour.s,
                    l: 0.83,
                    a: 1.0,
                },
            )
            .blur_radius(px(1.5))
            .spread_radius(px(0.5))]),
    )
}

/// Images: the local date-time stamp of a pasted image's file name,
/// `<YYYYMMDD>-<HHMMSS>` at the machine's UTC offset — the same conversion
/// the sidebar clock does, with [`civil_from_days`] and
/// [`local_utc_offset_secs`].
fn local_stamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let local = now + local_utc_offset_secs();
    let (year, month, day) = civil_from_days(local.div_euclid(86_400));
    let hour = local.div_euclid(3_600).rem_euclid(24);
    let minute = local.div_euclid(60).rem_euclid(60);
    let second = local.rem_euclid(60);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Images: save pasted image bytes as `<local date>-<local time>-<n>.<ext>`
/// in [`crate::images::images_dir`] — `~/.local/share/dsh-rs/images` in a
/// real build (the folder 0700, the file 0600), one temporary folder per
/// test process in a test build — never overwriting a file: `create_new`
/// fails on a name already on disk and the loop moves to the next `n`.
/// Returns the file name on success.
pub(crate) fn save_pasted_image(bytes: &[u8], ext: &str) -> Result<String, String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = crate::images::images_dir().ok_or("no home folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let stamp = local_stamp();
    for n in 1u64.. {
        let name = format!("{stamp}-{n}.{ext}");
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(&name))
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        };
        file.write_all(bytes).map_err(|e| e.to_string())?;
        // The open mode above is masked by umask; set 0600 for sure.
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        return Ok(name);
    }
    Err("no free image name".to_string())
}

/// Attachments task (Juan 2026-12-25): one attachment card of the composer
/// — the look of [`attachment_thumb`] with a ✕ that removes only that one.
fn attachment_card(
    index: usize,
    attachment: &attachments::Attachment,
    weak: WeakEntity<ChatView>,
) -> AnyElement {
    let mut card = div()
        .relative()
        .child(attachment_thumb(attachment, px(64.), px(120.)));
    card = card.child(
        div()
            .absolute()
            .top(px(-4.))
            .right(px(-4.))
            .child(
                Button::new(format!("attachment-remove-{index}"))
                    .label("✕")
                    .ghost()
                    .xsmall()
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak.upgrade() {
                            view.update(cx, |view, cx| view.remove_attachment(index, cx));
                        }
                    }),
            ),
    );
    card.into_any_element()
}

/// Attachments task: the look the transcript, the queue card and the
/// composer's cards share — an image is a thumbnail of `h` px, a file a
/// chip with its name and the full path in the tooltip.
fn attachment_thumb(attachment: &attachments::Attachment, h: Pixels, max_w: Pixels) -> AnyElement {
    match attachment {
        attachments::Attachment::Image(path) => {
            img(path.as_path()).h(h).max_w(max_w).rounded(px(6.)).into_any_element()
        }
        attachments::Attachment::File(path) => file_chip(path),
    }
}

/// Attachments task: the file chip — the name inside, the full path in the
/// tooltip. The transcript's user bubbles and the queue card share it.
pub(crate) fn file_chip(path: &std::path::Path) -> AnyElement {
    let full = path.to_string_lossy().to_string();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or(full.clone());
    div()
        .id(format!("attachment-file-{full}"))
        .tooltip(move |_: &mut Window, cx: &mut App| {
            let text = full.clone();
            cx.new(|_| PathTooltip { text }).into()
        })
        .flex()
        .flex_row()
        .items_center()
        .px(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(theme::nn_card())
        .border_1()
        .border_color(theme::nn_line())
        .max_w(px(160.))
        .child(
            div()
                .text_sm()
                .text_color(theme::nn_ink())
                .child(name),
        )
        .into_any_element()
}

/// Attachments task: the file chip's tooltip — the full path, one line.
struct PathTooltip {
    text: String,
}

impl Render for PathTooltip {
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
            .child(self.text.clone())
    }
}
