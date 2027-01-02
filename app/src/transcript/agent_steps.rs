//! The transcript's agent steps: the step and pair rows, their toggles, and the inner text states.
use super::*;

impl ChatView {

    /// One agent step: its line, and — while the step runs, or when
    /// the person opened it — its inner rows under a thin left border
    /// in the agent's colour, drawn with the shared row functions. A
    /// running block shows only its last rows; the rest sit behind an
    /// "N earlier rows" line. A step with no inner rows has only its
    /// line and no click.
    pub(super) fn render_agent_step(
        &self,
        index: usize,
        weak: &WeakEntity<ChatView>,
        cx: &App,
    ) -> AnyElement {
        let Some(chat) = self.active_chat() else {
            return div().into_any_element();
        };
        let Some(step) = chat.state.agent_step(index) else {
            return div().into_any_element();
        };
        let agent = step.agent.clone();
        let word = step.word.clone();
        let early = step.early;
        // The work ahead is the agent's activity on the piece the other
        // agent writes: the line says it works ahead on that piece, so
        // nobody reads it as writing it. A write that begins early, on top
        // of the other agent's unfinished work, says it begins early.
        // Every other word draws as it comes.
        let word = if word == "ahead" {
            "works ahead on".to_string()
        } else if word == "write" && early {
            "begins early".to_string()
        } else {
            word
        };
        let title = step.title.clone();
        let running = step.running;
        let open = step.is_open();
        let inner_items = step.inner.items.clone();
        let window_start = step.inner_window_start();
        let earlier = step.earlier_inner_rows();
        let show_all = step.show_all;
        let has_inner = !inner_items.is_empty();
        let (agent_a, agent_b) = yinyang::agent_pair_colors();
        let agent_color = match agent.as_str() {
            "A" => agent_a,
            "B" => agent_b,
            _ => theme::nn_dim_ink(),
        };
        let marker = if open { "▾" } else { "▸" };
        let tail = if running {
            "⋯".to_string()
        } else {
            step.duration_ms()
                .map(state::run_duration_label)
                .unwrap_or_default()
        };
        let mut header = div()
            .w_full()
            .px_4()
            .text_base()
            // Layout probe (layout_test): the header's painted bounds, so
            // the test can measure a finished block's height.
            .on_prepaint({
                let probe = self.bounds_probe.clone();
                move |bounds, _, _| {
                    probe
                        .borrow_mut()
                        .insert(format!("agent-step-{index}"), bounds);
                }
            })
            .text_color(theme::nn_dim_ink())
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .whitespace_nowrap()
            .overflow_hidden()
            .child(marker_box(marker))
            .child(div().text_color(agent_color).child(format!("Agent {agent}")))
            .child(format!("{word} · {title}"));
        if !tail.is_empty() {
            header = header.child(tail);
        }
        let mut header: AnyElement = header.into_any_element();
        if has_inner {
            header = div()
                .id(format!("agent-step-{index}"))
                .cursor_pointer()
                .on_click({
                    let weak = weak.clone();
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak.upgrade() {
                            view.update(cx, |v, cx| {
                                v.toggle_agent_step(index, cx);
                            });
                        }
                    }
                })
                .child(header)
                .into_any_element();
        }
        if !open || !has_inner {
            return header;
        }
        let mut block = div()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(agent_color)
            .pl_2();
        if earlier > 0 && running && !show_all {
            block = block.child(
                div()
                    .id(format!("agent-earlier-{index}"))
                    .px_4()
                    .text_base()
                    .text_color(theme::nn_dim_ink().alpha(0.85))
                    .cursor_pointer()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |v, cx| {
                                    v.toggle_agent_show_all(index, cx);
                                });
                            }
                        }
                    })
                    .child(format!("{earlier} earlier rows")),
            );
        }
        for inner in window_start..inner_items.len() {
            if matches!(
                self.inner_row_mark(index, inner),
                RowMark::Hidden
            ) {
                continue;
            }
            let gap = if inner == window_start {
                px(4.)
            } else {
                row_gap(&inner_items, inner)
            };
            block = block.child(
                div()
                    .mt(gap)
                    .child(self.render_row(
                        RowAddr::Step { step: index, inner },
                        weak,
                        cx,
                    )),
            );
        }
        div()
            .flex()
            .flex_col()
            .child(header)
            .child(block)
            .into_any_element()
    }

    /// Two-agent turns, chat task: the paired row. The pair — the
    /// current step of A and the current step of B, wherever they sit in
    /// the list — draws in the row of its later item, both blocks in one
    /// row: side by side, two equal halves (`flex_1`, basis 0, `min_w_0`,
    /// `overflow_hidden`), A's block on the left — when the reading
    /// column is wide enough (`pair_side_by_side`), stacked, first block
    /// on top, when narrow. Each half is the step's own
    /// `render_agent_step`, unchanged; a long line clips inside its half
    /// and never pushes the other. The wrapper carries the
    /// `agent-pair-{first}-{second}` probe.
    pub(super) fn render_agent_pair(
        &self,
        first: usize,
        second: usize,
        weak: &WeakEntity<ChatView>,
        cx: &App,
    ) -> AnyElement {
        let side_by_side = crate::pair_state::pair_side_by_side(self.current_reading_width());
        let probe_key = format!("agent-pair-{first}-{second}");
        let probe = self.bounds_probe.clone();
        let mut wrapper = div()
            .w_full()
            .on_prepaint(move |bounds, _, _| {
                probe.borrow_mut().insert(probe_key, bounds);
            });
        let half = |index: usize| -> AnyElement {
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(self.render_agent_step(index, weak, cx))
                .into_any_element()
        };
        if side_by_side {
            wrapper = wrapper
                .flex()
                .flex_row()
                .child(half(first))
                .child(half(second));
        } else {
            wrapper = wrapper
                .flex()
                .flex_col()
                .child(half(first))
                .child(half(second));
        }
        wrapper.into_any_element()
    }

    /// A click on an agent step's line: toggle the person's open mark.
    /// Opening a block of a session loaded from its log makes the
    /// inner markdown states then, not all at once at load.
    pub(crate) fn toggle_agent_step(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            chat.state.toggle_agent_step(index);
        }
        if self
            .active_chat()
            .and_then(|chat| chat.state.agent_step(index))
            .is_some_and(|step| step.is_open())
        {
            self.ensure_agent_text_states(index, cx);
        }
        cx.notify();
    }

    /// A click on "N earlier rows": show every inner row.
    pub(crate) fn toggle_agent_show_all(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            chat.state.toggle_agent_show_all(index);
        }
        cx.notify();
    }

    /// Make the markdown states of a step's inner assistant-text
    /// items that do not have one yet, from their stored text.
    fn ensure_agent_text_states(&mut self, step: usize, cx: &mut Context<Self>) {
        let Some(chat) = self.active_chat_mut() else {
            return;
        };
        let Some(agent_step) = chat.state.agent_step(step) else {
            return;
        };
        let texts: Vec<(usize, String)> = agent_step
            .inner
            .items
            .iter()
            .enumerate()
            .filter(|(idx, item)| {
                item.kind == ItemKind::AssistantText && !chat.agent_text_states.contains_key(&(step, *idx))
            })
            .map(|(idx, item)| (idx, item.text.clone()))
            .collect();
        for (inner, text) in texts {
            let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
            chat.agent_text_states.insert((step, inner), ts);
        }
    }

}
