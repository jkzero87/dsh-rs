//! The transcript's shared row drawing: the reasoning, text and tool rows.
use super::*;

/// Code blocks task: the copy button of every fenced code block — the kit's
/// [`Clipboard`] in the block's top-right corner, through the TextView's
/// `code_block_actions`. The value is the block's exact text: no fences, no
/// language name, no added final newline; the Clipboard turns into a check
/// for two seconds after the copy. The id carries the block's span, so two
/// blocks in one reply keep their own buttons — and their own clipboard.
/// One shared builder: the main chat and the agents' replies draw their
/// assistant text through this same row (`render_text_row`), so both get the
/// button here.
fn code_block_copy(code: &CodeBlock, _: &mut Window, _: &mut App) -> Clipboard {
    let id = match code.span.map(|span| span.start) {
        Some(start) => format!("copy-code-{start}"),
        None => "copy-code".into(),
    };
    Clipboard::new(id).value(code.code())
}

impl ChatView {

    /// Shared row drawing: the main chat and the agent blocks call
    /// these with the row's address. `chat` is read through the
    /// address, so the same row draws the same way in both places.
    pub(super) fn render_reasoning_row(
        &self,
        addr: RowAddr,
        weak: &WeakEntity<ChatView>,
        _cx: &App,
    ) -> AnyElement {
        let Some(chat) = self.active_chat() else {
            return div().into_any_element();
        };
        let Some(item) = self.row_item(chat, addr) else {
            return div().into_any_element();
        };
        // Reasoning row: left-aligned with the same left edge, size and
        // muted colour as the tool rows (Juan 2026-12-18); a plain div,
        // not a centred button. Clicking toggles the collapsed preview.
            let preview = first_line_preview(&item.text, 90);
            let marker = if item.open { "▾" } else { "▸" };
            let probe_key = addr.row_probe();
                let row = div()
                .id(addr.element_id("reasoning"))
                // Layout probe (layout_test): the row's painted bounds,
                // so the test can measure row heights and the gaps
                // between consecutive rows. Zero-cost in normal use.
                .on_prepaint({
                    let probe = self.bounds_probe.clone();
                    move |bounds, _, _| {
                        probe
                            .borrow_mut()
                            .insert(probe_key, bounds);
                    }
                })
                .w_full()
                .px_4()
                .text_base()
                // Design task step 3: reasoning rows are the most muted
                // tone in the transcript.
                .text_color(theme::nn_dim_ink().alpha(0.85))
                .cursor_pointer()
                .on_click({
                    let weak = weak.clone();
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak.upgrade() {
                            view.update(cx, |v, cx| {
                                v.toggle_reasoning_addr(addr, cx);
                            });
                        }
                    }
                })
                // Design task step 3: the ▸/▾ marker is a fixed-width
                // MONO box (Dosis lacks it); the preview is one line, cut
                // with an ellipsis.
                .child(
                    div()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .mr(theme::SP_XS)
                                .child(marker_box(marker)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(format!("reasoning · {preview}")),
                        ),
                );
            if item.open {
                div()
                    .child(row)
                    .child(
                        div()
                            .px_6()
                            .pb_2()
                            .text_base()
                            .text_color(theme::nn_dim_ink().alpha(0.85))
                            .child(item.text.clone()),
                    ).into_any_element()
            } else {
                div().child(row).into_any_element()
            }
    }

    /// Assistant text: the markdown view of the row's state. The
    /// ASK and Fix extras below belong to the main chat only.
    pub(super) fn render_text_row(
        &self,
        addr: RowAddr,
        weak: &WeakEntity<ChatView>,
        _cx: &App,
    ) -> AnyElement {
        let Some(chat) = self.active_chat() else {
            return div().into_any_element();
        };
        let Some(item) = self.row_item(chat, addr) else {
            return div().into_any_element();
        };
            let text_view: AnyElement = self
                .row_text_state(chat, addr)
                .as_ref()
                // Design task step 1: the MONO/13 px code style and a
                // 1.55 line height for the assistant prose. gpui's
                // line height is a rem/px length, not a pure font
                // multiplier, so 1.55 is expressed in rems.
                .map(|ts| {
                    TextView::new(ts)
                        .selectable(true)
                        .stream_fade(true)
                        .style(text_view_style())
                        // Code blocks task: the copy button of every fenced
                        // code block, through the kit's TextView.
                        .code_block_actions(code_block_copy)
                        // Design task step 3: bullet/number markers get
                        // the dim ink through the kit's list_style (a
                        // kit refinement, not a patch), so lists read
                        // as one calm surface.
                        .list_style(
                            StyleRefinement::default()
                                .text_color(theme::nn_dim_ink()),
                        )
                        .line_height(rems(1.55))
                        .into_any_element()
                })
                .unwrap_or_else(|| div().into_any_element());
            let mut col = div().w_full().px_4().child(text_view);
            if let RowAddr::Main(index) = addr {
            // ASK task (Juan 2026-12-23): an end-of-reply ASK block is
            // drawn under the text as the question and its answer
            // buttons — while the turn is not running. The buttons live
            // only while no user message follows this item; after an
            // answer, the question stays and the buttons go.
            if let Some((_, question, options)) = ask::split_ask(&item.text) {
                if !chat.state.turn_running() {
                    col = col.child(
                        div()
                            .mt(px(10.))
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(16.))
                            .text_color(theme::nn_ink())
                            .child(question),
                    );
                    let answered = chat.state.items[index + 1..]
                        .iter()
                        .any(|item| item.kind == ItemKind::User);
                    if !answered {
                        col = col.child(
                            div()
                                .mt(px(8.))
                                .w_full()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(8.))
                                .children(options.into_iter().enumerate().map(
                                    |(oi, option)| {
                                        div()
                                            .id(format!("ask-option-{index}-{oi}"))
                                            .max_w_full()
                                            .whitespace_normal()
                                            .cursor_pointer()
                                            .px_3()
                                            .py_1()
                                            .rounded(px(8.))
                                            .border_1()
                                            .border_color(Hsla::from(rgb(0x1D5561)))
                                            .bg(Hsla::from(rgb(0x0E2F38)))
                                            .text_color(Hsla::from(rgb(0x7FD6DE)))
                                            .text_size(px(15.))
                                            .hover(|style| {
                                                style.bg(Hsla::from(rgb(0x12303A)))
                                            })
                                            .on_click({
                                                let weak = weak.clone();
                                                let option = option.clone();
                                                move |_: &ClickEvent,
                                                      window: &mut Window,
                                                      cx: &mut App| {
                                                    if let Some(view) =
                                                        weak.upgrade()
                                                    {
                                                        view.update(cx, |view, cx| {
                                                            view.answer_ask(
                                                                &option, window, cx,
                                                            );
                                                        });
                                                    }
                                                }
                                            })
                                            .child(option)
                                    },
                                )),
                        );
                    }
                }
            }
            // Fix task (Juan 2026-12-25): a review report — the last
            // assistant text of a turn answering a review request —
            // draws a small "Fix" button under the text while no turn
            // runs. Its click opens a new session with the fix prompt
            // of the report ready in the composer; it does not send
            // it. The look is the ASK option buttons'.
            if review::is_review_report(&chat.state.items, index)
                && !chat.state.turn_running()
            {
                col = col.child(
                    div()
                        .mt(px(8.))
                        .flex()
                        .flex_row()
                        .child(
                            div()
                                .id(format!("fix-report-{index}"))
                                .max_w_full()
                                .whitespace_normal()
                                .cursor_pointer()
                                .px_3()
                                .py_1()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(Hsla::from(rgb(0x1D5561)))
                                .bg(Hsla::from(rgb(0x0E2F38)))
                                .text_color(Hsla::from(rgb(0x7FD6DE)))
                                .text_size(px(15.))
                                .hover(|style| {
                                    style.bg(Hsla::from(rgb(0x12303A)))
                                })
                                .on_click({
                                    let weak = weak.clone();
                                    move |_: &ClickEvent,
                                          _: &mut Window,
                                          cx: &mut App| {
                                        if let Some(view) =
                                            weak.upgrade()
                                        {
                                            view.update(cx, |view, cx| {
                                                view.start_fix(index, cx);
                                            });
                                        }
                                    }
                                })
                                .child("Fix"),
                        ),
                );
            }
                }
            col.into_any_element()
    }

    /// A tool call row with its result marker. File names open the
    /// file beside the chat, as in the main chat.
    pub(super) fn render_tool_row(
        &self,
        addr: RowAddr,
        weak: &WeakEntity<ChatView>,
        cx: &App,
    ) -> AnyElement {
        let Some(chat) = self.active_chat() else {
            return div().into_any_element();
        };
        let Some(item) = self.row_item(chat, addr) else {
            return div().into_any_element();
        };
        let tokens = cx.theme().semantic_tokens();
            let Some(tool) = &item.tool else {
                return div().into_any_element();
            };
            let (mut marker, mut failed) = match tool.status {
                state::ToolStatus::Running => ("⋯", false),
                // A ran bash call is never an error in dsh, but a
                // non-zero exit or a killed command still reads as a
                // failure: the trailing marker in the result text (the
                // `result_note`) turns the tick into a cross.
                state::ToolStatus::Ok if tool.result_note.is_some() => ("✗", true),
                state::ToolStatus::Ok => ("✓", false),
                state::ToolStatus::Error => ("✗", true),
            };
            let mut note = tool.result_note.clone();
            // Piece: background commands — a background job row with a job
            // is driven by the job's state: ⋯ "running" while it runs, and
            // ✓/✗ with its exit code when it ends. Rows without a job (the
            // cap refusal, a spawn failure) and every other row keep the
            // result-driven marker and note above.
            if tool.background {
                if let Some(job) = &tool.job {
                    marker = job.marker();
                    failed = !(job.running || job.ok);
                    note = Some(job.text());
                }
            }
            // Design task step 3: the tick is cyan while the call is ok or
            // running and stays red when it failed (red = failed). The
            // tool name reads in the dim ink and its argument in a more
            // muted tone; the row is one line, cut with an ellipsis.
            let tick_color = if failed {
                tokens.colors.destructive_foreground
            } else {
                theme::nn_cyan()
            };
            let mut argument = String::new();
            if !tool.args.is_empty() {
                argument.push_str(&tool.args);
            }
            if let Some(note) = &note {
                if !argument.is_empty() {
                    argument.push(' ');
                }
                argument.push_str(&format!("— {note}"));
            }
            // File panel part 1: when the call names a file (`read`,
            // `edit` or `write` with a `file_path`), the argument is
            // clickable — pointer cursor, underlined and cyan on hover —
            // and the click opens the file beside the chat at the
            // call's first line. The other rows stay as they are.
            let file = tool.file.clone();
            // File panel part 3: an `edit` row passes a clone of its
            // edit with the click; the background read finds the line
            // to open at — the first line of that edit's own range,
            // with 3 lines above it, or the row's line without a
            // range. No file is read while the row is drawn. Rows
            // without an edit carry None, as every other caller does.
            let edit = tool.edit.clone();
            // Tool call time piece 2: layout probes (layout_test) for the
            // argument and the time at the row's right end, so the tests
            // can measure that the time never covers the command.
            let arg_probe_key = addr.element_id("tool-arg");
            let time_probe_key = addr.element_id("tool-time");
            let argument_row: AnyElement = match file {
                Some((file_path, line)) => div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme::nn_dim_ink())
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(argument)
                    .id(addr.element_id("tool-file"))
                    .cursor_pointer()
                    .hover(|style| style.text_color(theme::nn_cyan()).underline())
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.open_file(file_path.clone(), line, edit.clone(), cx);
                                });
                            }
                        }
                    })
                    .on_prepaint({
                        let probe = self.bounds_probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert(arg_probe_key.clone(), bounds);
                        }
                    })
                    .into_any_element(),
                None => div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme::nn_dim_ink())
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(argument)
                    .on_prepaint({
                        let probe = self.bounds_probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert(arg_probe_key, bounds);
                        }
                    })
                    .into_any_element(),
            };
            // Tool call time piece 2: the time text at the row's right end
            // — muted, and never shrunk, so the command (flex_1, ellipsis)
            // is cut before it. A running call measures at draw time: the
            // window's 1 Hz tick (main.rs `ensure_tick`, alive only while a
            // turn runs) redraws the row once per second, and no timer of
            // its own is added — with nothing running nothing redraws. An
            // ended call carries its duration in the state and never reads
            // the clock. `tool_time_text` gives nothing under 5 s: the div
            // then draws an empty child, zero size.
            let now_ms = if tool.duration_ms.is_none() {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_millis() as u64)
            } else {
                None
            };
            let time_element = div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_color(theme::nn_dim_ink())
                .on_prepaint({
                    let probe = self.bounds_probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert(time_probe_key, bounds);
                    }
                })
                .child(state::tool_time_text(tool, now_ms).unwrap_or_default());
            let probe_key = addr.row_probe();
            // Layout probe (layout_test): see the reasoning row.
            div()
                .w_full()
                .px_4()
                .text_base()
                .on_prepaint({
                    let probe = self.bounds_probe.clone();
                    move |bounds, _, _| {
                        probe
                            .borrow_mut()
                            .insert(probe_key, bounds);
                    }
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .text_color(tick_color)
                                .mr(theme::SP_XS)
                                .child(marker_box(marker)),
                        )
                        .child(
                            div()
                                .text_color(theme::nn_ink())
                                .flex_shrink_0()
                                .child(format!("{} ", tool.name)),
                        )
                        .child(argument_row)
                        .child(time_element),
                ).into_any_element()
    }

}
