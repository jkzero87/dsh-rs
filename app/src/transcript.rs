use super::*;

/// Window dock task STEP 4: what the transcript draws for one item index.
/// One list row per item keeps the indices: a closed run's head draws the
/// fold line, its other members draw nothing and take no gap.
pub(crate) enum RowMark {
    /// The row draws itself as today.
    Normal,
    /// The first item of a closed run: the row draws the run's fold line
    /// ("▸ Worked 4m 12s · read 9 files, ...") and nothing else.
    ClosedRunHead(StepRun),
    /// The first item of an open run: the fold line plus the row as today.
    OpenRunHead(StepRun),
    /// A hidden member of a closed run: nothing, no gap.
    Hidden,
}

/// Where a row lives: a main item, or an inner item of the agent step
/// behind the main item at `step`. The shared row functions take this
/// address; the toggles take it too.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RowAddr {
    Main(usize),
    Step { step: usize, inner: usize },
}

impl RowAddr {
    fn row_probe(&self) -> String {
        match self {
            RowAddr::Main(index) => format!("row-{index}"),
            RowAddr::Step { step, inner } => format!("agent-row-{step}-{inner}"),
        }
    }
    fn element_id(&self, kind: &str) -> String {
        match self {
            RowAddr::Main(index) => format!("{kind}-{index}"),
            RowAddr::Step { step, inner } => format!("agent-{kind}-{step}-{inner}"),
        }
    }
}

impl ChatView {

    /// One item's row. A closed run's head draws only its fold line; an
    /// open run's head draws the fold line plus the item's row as today;
    /// a hidden member draws nothing.
    pub(crate) fn render_item(
        &self,
        index: usize,
        weak: &WeakEntity<ChatView>,
        cx: &App,
    ) -> AnyElement {
        self.render_row(RowAddr::Main(index), weak, cx)
    }

    fn render_row(&self, addr: RowAddr, weak: &WeakEntity<ChatView>, cx: &App) -> AnyElement {
        let mark = match addr {
            RowAddr::Main(index) => self.row_mark(index),
            RowAddr::Step { step, inner } => self.inner_row_mark(step, inner),
        };
        match mark {
            RowMark::Hidden => div().into_any_element(),
            RowMark::ClosedRunHead(run) => {
                self.step_run_fold_line(&run, false, addr, weak).into_any_element()
            }
            RowMark::OpenRunHead(run) => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(self.step_run_fold_line(&run, true, addr, weak))
                .child(self.render_item_body_addr(addr, weak, cx))
                .into_any_element(),
            RowMark::Normal => self.render_item_body_addr(addr, weak, cx).into_any_element(),
        }
    }

    /// What `index` draws in `state` — from its grouped agent-step runs.
    /// A run's open state lives on the state (keyed by the run's start),
    /// so it survives new messages. `turn_active` decides whether a run
    /// at the end still grows: for a main list it is the turn running,
    /// for an inner list the step running.
    fn row_mark_in(state: &ChatState, index: usize, turn_active: bool) -> RowMark {
        let runs = agent_step_runs(&state.items, turn_active);
        for run in &runs {
            if index == run.start {
                return if state.step_run_open(run.start) {
                    RowMark::OpenRunHead(run.clone())
                } else {
                    RowMark::ClosedRunHead(run.clone())
                };
            }
            if index > run.start && index < run.start + run.len {
                return RowMark::Hidden;
            }
        }
        RowMark::Normal
    }

    pub(crate) fn row_mark(&self, index: usize) -> RowMark {
        let Some(chat) = self.active_chat() else {
            return RowMark::Normal;
        };
        // Two-agent turns, chat task: when this item is the second of a
        // pair of adjacent open steps of different agents, the first
        // item's row draws both blocks (side by side when the column is
        // wide, stacked when narrow), so this row draws nothing and
        // takes no gap.
        if let Some((_, second)) = self.pair_at(&chat.state, index) {
            if second == index {
                return RowMark::Hidden;
            }
        }
        Self::row_mark_in(&chat.state, index, chat.state.turn_running())
    }

    /// The pair of adjacent open steps of different agents that the item
    /// at `index` belongs to, as `(first, second)` in agent-name order
    /// (the shared [`crate::pair_state::agent_step_pair`]), when the item
    /// is one of the two. A single step, a closed step, a non-agent item
    /// or a step beside one of the same agent gives `None`.
    ///
    /// The partition is disjoint: three adjacent open steps (A, B, A — a
    /// retry keeps the hand-opened first step open) pair the first two
    /// and leave the third to draw alone, so no block is shared between
    /// two pair rows.
    fn pair_at(&self, state: &ChatState, index: usize) -> Option<(usize, usize)> {
        // The pair starting at `index` (items index, index + 1), when the
        // item at `index` is free — not already the second half of the
        // pair before it.
        if crate::pair_state::agent_step_pair(state, index).is_some()
            && !self.pair_consumed(state, index)
        {
            return crate::pair_state::agent_step_pair(state, index);
        }
        // …or the pair ending at `index` (items index - 1, index), when
        // that pair is drawn.
        if index >= 1 {
            if let Some(pair) = crate::pair_state::agent_step_pair(state, index - 1) {
                if !self.pair_consumed(state, index - 1) {
                    return Some(pair);
                }
            }
        }
        None
    }

    /// Whether the item at `index` is already paired with the item
    /// before it in the disjoint partition: the pair starting at
    /// `index - 1` is drawn (the item at `index - 1` is free), so the
    /// item at `index` is its second half and starts no pair of its own.
    fn pair_consumed(&self, state: &ChatState, index: usize) -> bool {
        if index == 0 {
            return false;
        }
        crate::pair_state::agent_step_pair(state, index - 1).is_some()
            && !self.pair_consumed(state, index - 1)
    }

    fn inner_row_mark(&self, step: usize, inner: usize) -> RowMark {
        let Some(chat) = self.active_chat() else {
            return RowMark::Normal;
        };
        let Some(agent_step) = chat.state.agent_step(step) else {
            return RowMark::Normal;
        };
        Self::row_mark_in(&agent_step.inner, inner, agent_step.running)
    }

    /// The item a row address reads.
    fn row_item<'a>(&self, chat: &'a SessionChat, addr: RowAddr) -> Option<&'a Item> {
        match addr {
            RowAddr::Main(index) => chat.state.items.get(index),
            RowAddr::Step { step, inner } => chat
                .state
                .agent_step(step)
                .and_then(|agent_step| agent_step.inner.items.get(inner)),
        }
    }

    /// The markdown state a row address reads, if one was made.
    fn row_text_state(&self, chat: &SessionChat, addr: RowAddr) -> Option<Entity<TextViewState>> {
        match addr {
            RowAddr::Main(index) => chat.text_states.get(&index).cloned(),
            RowAddr::Step { step, inner } => chat.agent_text_states.get(&(step, inner)).cloned(),
        }
    }

    /// The fold line of a grouped run — the ▸/▾ marker box and the run's
    /// text, muted. Clicking it opens the run (the rows as today appear
    /// under the line) and closes it again. Shared by the main chat and
    /// the agent blocks: the click toggles the run of the address.
    fn step_run_fold_line(
        &self,
        run: &StepRun,
        open: bool,
        addr: RowAddr,
        weak: &WeakEntity<ChatView>,
    ) -> impl IntoElement {
        let text = run.text.clone();
        let marker = if open { "▾" } else { "▸" };
        div()
            .id(addr.element_id("step-run"))
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .px_4()
            .text_base()
            // The line is muted, like the reasoning rows it replaces.
            .text_color(theme::nn_dim_ink())
            .cursor_pointer()
            .whitespace_nowrap()
            .overflow_hidden()
            .on_click({
                let weak = weak.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |v, cx| {
                            v.toggle_step_run_addr(addr, cx);
                        });
                    }
                }
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(marker_box(marker))
                    .child(text),
            )
    }

    fn render_item_body_addr(
        &self,
        addr: RowAddr,
        weak: &WeakEntity<ChatView>,
        cx: &App,
    ) -> impl IntoElement {
        // Piece 10 step 4b: rows render the session on screen; the other
        // sessions' transcripts live in their own SessionChat and are only
        // drawn when their row is opened.
        let Some(chat) = self.active_chat() else {
            return div();
        };
        let Some(item) = self.row_item(chat, addr) else {
            return div();
        };
        // Inner rows are text, thinking, tool calls and notices only;
        // the main-only kinds never appear inside a step.
        if matches!(addr, RowAddr::Step { .. })
            && !matches!(
                item.kind,
                ItemKind::Reasoning
                    | ItemKind::AssistantText
                    | ItemKind::ToolCall
                    | ItemKind::Notice
            )
        {
            return div();
        }
        // Only the main arms below use a plain index; inner rows go
        // through the shared functions or the Notice arm.
        let index = match addr {
            RowAddr::Main(index) => index,
            RowAddr::Step { .. } => usize::MAX,
        };
        let tokens = cx.theme().semantic_tokens();
        match item.kind {
            // User message: a bubble that fits its text up to 620 px and sits
            // right-aligned (Juan 2026-12-18). The outer row is a flex
            // container so `justify_end` right-aligns the shrink-to-fit
            // bubble. Attachments task (Juan 2026-12-25): the item's stored
            // text splits — the attachments draw as cards above the
            // remaining text (an image a thumbnail, a file a chip); the
            // markers never show and the stored item text does not change.
            ItemKind::User => {
                let (text, attachments) = attachments::split(&item.text);
                let content: AnyElement = if attachments.is_empty() {
                    user_message_text(&item.text)
                } else {
                    let mut col = div().flex().flex_col().gap(px(8.));
                    col = col.child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            // Chip-height task (Juan 2026-12-25): the row
                            // aligns its children at the bottom — without
                            // it the flex children stretch and a file chip
                            // grows to the height of the image beside it.
                            .items_end()
                            .gap(px(8.))
                            .children(attachments.into_iter().map(|attachment| {
                                match attachment {
                                    attachments::Attachment::Image(path) => img(path)
                                        .max_w(px(360.))
                                        .max_h(px(240.))
                                        .object_fit(ObjectFit::Contain)
                                        .rounded(px(6.))
                                        .into_any_element(),
                                    attachments::Attachment::File(path) => {
                                        // The chip's bounds go in the probe
                                        // as `file-chip-{index}`, zero-size
                                        // canvas and layout-neutral like the
                                        // other probes, so the layout tests
                                        // can compare its height with the
                                        // chip of a message that has no
                                        // image beside it.
                                        let chip_probe = self.bounds_probe.clone();
                                        div()
                                            .on_prepaint(move |bounds, _, _| {
                                                chip_probe
                                                    .borrow_mut()
                                                    .insert(format!("file-chip-{index}"), bounds);
                                            })
                                            .child(crate::composer::file_chip(&path))
                                            .into_any_element()
                                    }
                                }
                            })),
                    );
                    if !text.is_empty() {
                        col = col.child(user_message_text(&text));
                    }
                    col.into_any_element()
                };
                // "Go back" task (Juan 2026-12-23): the row's "Go back"
                // button opens a copy of the session that ends just before
                // this message. It shows only when the message names a
                // turn and no turn runs; it is invisible until the mouse
                // is over the row (gpui group / group_hover) — `invisible`
                // keeps its space, so the row's height never changes.
                let show_go_back =
                    chat.state.turn_of_item(index).is_some() && !chat.state.turn_running();
                let mut row = div()
                    .w_full()
                    .px_4()
                    .flex()
                    .justify_end()
                    .items_center()
                    .group(format!("user-row-{index}"));
                if show_go_back {
                    row = row.child(
                        div()
                            .id(format!("go-back-{index}"))
                            .text_size(px(14.))
                            .text_color(theme::nn_dim_ink())
                            .group_hover(format!("user-row-{index}"), |style| {
                                style.visible().text_color(theme::nn_cyan())
                            })
                            .mr(px(10.))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .invisible()
                            .on_click({
                                let weak = weak.clone();
                                move |_: &ClickEvent, _window: &mut Window, cx: &mut App| {
                                    if let Some(view) = weak.upgrade() {
                                        view.update(cx, |view, cx| {
                                            view.go_back(index, cx);
                                        });
                                    }
                                }
                            })
                            .child("Go back"),
                    );
                }
                row.child(
                    // Piece 10 step 5: the skin's user bubble — the card
                    // `#081820E0` with a `--nn-line` edge, a 3 px magenta
                    // left bar and the `-4px 0 14px #FF2E8822` glow. GPUI
                    // has no per-side border colour, so the bar is a child
                    // strip with the bubble's rounded left corners.
                    // Design task step 3: the bubble keeps its card, magenta
                    // bar and glow, but is capped at 85% of the reading column
                    // (a fraction, so it scales when the window is narrow).
                    div()
                        .max_w(relative(0.85))
                        .px_3()
                        .py_2()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme::nn_line())
                        .bg(theme::nn_card())
                        .shadow(vec![BoxShadow::new(
                            px(-4.),
                            px(0.),
                            theme::nn_bubble_glow(),
                        )
                        .blur_radius(px(14.))])
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .w(px(3.))
                                .rounded_tl(px(8.))
                                .rounded_bl(px(8.))
                                .bg(theme::nn_magenta()),
                        )
                        // "@" file mentions are drawn in cyan inside the sent
                        // message (the prompt still receives the plain text).
                        .child(content),
                )
            }
            // Reasoning row: left-aligned with the same left edge, size and
            // muted colour as the tool rows (Juan 2026-12-18); a plain div,
            // not a centred button. Clicking toggles the collapsed preview.
            ItemKind::Reasoning => div().child(self.render_reasoning_row(addr, weak, cx)),
            ItemKind::AssistantText => div().child(self.render_text_row(addr, weak, cx)),
            ItemKind::ToolCall => div().child(self.render_tool_row(addr, weak, cx)),
            ItemKind::Notice => div()
                .w_full()
                .px_4()
                .text_sm()
                .text_color(tokens.colors.muted_foreground)
                .child(item.text.clone()),
            // Approval card (piece 10 step 3): sits where the guarded tool
            // call is about to appear, shows the full command escaped and
            // scrollable (never truncated), the folder, plain access words,
            // the model's own justification and the judge rule that
            // deferred it, plus the two buttons. Once answered or cancelled
            // it collapses to one muted line.
            ItemKind::Approval => {
                let Some(info) = item.approval.clone() else {
                    return div();
                };
                if info.status != ApprovalStatus::Pending {
                    let verdict = match info.status {
                        ApprovalStatus::Allowed => "allowed",
                        ApprovalStatus::Denied => "denied",
                        _ => "cancelled",
                    };
                    return div()
                        .w_full()
                        .px_4()
                        .text_sm()
                        .text_color(tokens.colors.muted_foreground)
                        .child(format!("Approval {verdict} · {}", info.tool));
                }
                let deny_button = Button::new(format!("approval-deny-{index}"))
                    .label("Deny")
                    .secondary()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.answer_approval(index, ApprovalChoice::Deny, window, cx);
                                });
                            }
                        }
                    });
                let allow_button = Button::new(format!("approval-allow-{index}"))
                    .label("Allow once")
                    .primary()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.answer_approval(index, ApprovalChoice::Once, window, cx);
                                });
                            }
                        }
                    });
                // The turn grant ("Allow for this task"): the third button
                // sits between Deny and Allow once, and only on a card whose
                // `canGrantTurn` is true. It answers `allowed-turn`; the
                // muted line under the buttons says what the grant covers.
                let grant_button = if info.can_grant_turn {
                    Some(
                        // The wrapper carries the layout-test probe: the
                        // grant button exists only on coverable cards.
                        div()
                            .on_prepaint({
                                let probe = self.bounds_probe.clone();
                                move |bounds, _, _| {
                                    probe.borrow_mut().insert(
                                        "approval-grant-button".into(),
                                        bounds,
                                    );
                                }
                            })
                            .child(
                                Button::new(format!("approval-allow-turn-{index}"))
                                    .label("Allow for this task")
                                    .secondary()
                                    .on_click({
                                        let weak = weak.clone();
                                        move |_: &ClickEvent,
                                              window: &mut Window,
                                              cx: &mut App| {
                                            if let Some(view) = weak.upgrade() {
                                                view.update(cx, |view, cx| {
                                                    view.answer_approval(
                                                        index,
                                                        ApprovalChoice::Turn,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                        }
                                    }),
                            ),
                    )
                } else {
                    None
                };
                let buttons = div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .pt_1()
                    // Layout test: the painted bounds of the button row.
                    .on_prepaint({
                        let probe = self.bounds_probe.clone();
                        move |bounds, _, _| {
                            probe
                                .borrow_mut()
                                .insert("approval-buttons".into(), bounds);
                        }
                    })
                    .child(deny_button);
                let buttons = match grant_button {
                    Some(grant_button) => buttons.child(grant_button),
                    None => buttons,
                };
                let buttons = buttons.child(allow_button);
                let grant_note = if info.can_grant_turn {
                    Some(
                        div()
                            .on_prepaint({
                                let probe = self.bounds_probe.clone();
                                move |bounds, _, _| {
                                    probe.borrow_mut().insert(
                                        "approval-grant-note".into(),
                                        bounds,
                                    );
                                }
                            })
                            .text_sm()
                            .text_color(tokens.colors.muted_foreground)
                            .child("Commands run outside the sandbox until this turn ends."),
                    )
                } else {
                    None
                };
                div()
                    .w_full()
                    .px_4()
                    .py_1()
                    .child(
                        div()
                            .max_w(px(620.))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .px_3()
                            .py_3()
                            // Piece 10 step 5: the skin has no approval
                            // surface, so the card takes the theme's
                            // language — opaque `#0A1C24` (the translucent
                            // card would need a live blur), the amber neon
                            // as its edge and a soft amber glow. Design task
                            // step 5: square corners with amber HUD corners
                            // over the 1 px border.
                            .relative()
                            .border_1()
                            .border_color(theme::nn_amber())
                            .bg(theme::nn_card_solid())
                            .shadow(vec![BoxShadow::new(
                                px(0.),
                                px(0.),
                                theme::nn_amber().alpha(0.15),
                            )
                            .blur_radius(px(12.))])
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::nn_amber())
                                    .child(match info.agent.as_deref() {
                                        Some(agent) => {
                                            format!("Agent {agent} asks · {}", info.tool)
                                        }
                                        None => {
                                            format!("Approval needed · {}", info.tool)
                                        }
                                    }),
                            )
                            .child(
                                // The full command, escaped on the way in:
                                // no control character can move the cursor
                                // or hide text, and nothing is truncated —
                                // the block scrolls instead. The outer div
                                // carries the cap and the layout probe; the
                                // Scrollable keeps the caller's maximum size
                                // as its viewport and scrolls the content
                                // inside it (the kit strips the max from the
                                // content so the block can overflow).
                                div()
                                    .max_h(px(240.))
                                    .on_prepaint({
                                        let probe = self.bounds_probe.clone();
                                        move |bounds, _, _| {
                                            probe
                                                .borrow_mut()
                                                .insert("approval-target".into(), bounds);
                                        }
                                    })
                                    .child(
                                        div()
                                            .max_h(px(240.))
                                            .font_family(theme::MONO)
                                            .text_sm()
                                            .overflow_y_scrollbar()
                                            .child(info.target.clone()),
                                    ),
                            )
                            // What will be done, from the call's arguments
                            // (piece 10 step 3): edit's old/new text,
                            // write's content. Already escaped and capped
                            // at eight lines on the way in (state.rs), so
                            // no block scrolls.
                            .children(info.details.iter().map(|detail| {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(tokens.colors.muted_foreground)
                                            .child(format!("{}:", detail.label)),
                                    )
                                    .child(
                                        div()
                                            .font_family(theme::MONO)
                                            .text_sm()
                                            .child(detail.text.clone()),
                                    )
                            }))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors.muted_foreground)
                                    .child(format!("Session folder: {}", info.folder)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors.muted_foreground)
                                    .child(format!("Access: {}", info.access)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .child(format!("The model says: {}", info.justification)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors.muted_foreground)
                                    .child(format!(
                                        "Why you are asked: {}",
                                        defer_sentence(&info.rule).unwrap_or(&info.rule)
                                    )),
                            )
                            .child(buttons)
                            // The muted line under the buttons, on a grant
                            // card only: it says what "Allow for this task"
                            // lets run, and for how long.
                            .when_some(grant_note, |this, note| this.child(note))
                            // Design task step 5: amber HUD corners in the
                            // top-left and bottom-right of the approval card.
                            .child(theme::hud_corners_color(theme::nn_amber())),
                    )
            }
            // Piece 11: the end-of-turn file-changes card. Folded by default
            // to one header line — "N files changed  +A -R" — that unfolds on
            // click to a row per file; clicking a file unfolds its diff, one
            // file at a time, so a large diff never slows the scroll. Added
            // lines are green, removed red, context neutral, all monospace,
            // in the theme's diff palette (theme.rs guards the contrast).
            ItemKind::FileChanges => {
                let Some(changes) = item.changes.clone() else {
                    return div();
                };
                let n = changes.files.len();
                let marker = if item.open { "▾" } else { "▸" };
                // The header: marker + count, then the coloured totals.
                let header = div()
                    .id(format!("changes-{index}"))
                    // Layout probe (layout_test): the row's painted bounds.
                    .on_prepaint({
                        let probe = self.bounds_probe.clone();
                        move |bounds, _, _| {
                            probe
                                .borrow_mut()
                                .insert(format!("row-{index}"), bounds);
                        }
                    })
                    .w_full()
                    .px_4()
                    .py_1()
                    .text_sm()
                    .text_color(tokens.colors.muted_foreground)
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |v, cx| {
                                    v.toggle_changes_card(index, cx);
                                });
                            }
                        }
                    })
                    // The ▸/▾ marker is a fixed-width MONO box (Dosis lacks
                    // it), grouped tight against the count.
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(marker_box(marker))
                            .child(format!("{n} files changed")),
                    )
                    .child(
                        div()
                            .text_color(theme::nn_diff_add_fg())
                            .child(format!("+{}", changes.added)),
                    )
                    .child(
                        div()
                            .text_color(theme::nn_diff_del_fg())
                            .child(format!("-{}", changes.removed)),
                    )
                    // Review task (Juan 2026-12-25): the small "Review"
                    // button at the right end of the header, folded and
                    // unfolded alike (the header serves both states). Its
                    // click stops propagation, so the card does not fold or
                    // unfold; the look is the user row's "Go back" button.
                    .child(div().flex_1())
                    .child(
                        div()
                            .id(format!("review-{index}"))
                            .text_size(px(14.))
                            .text_color(theme::nn_dim_ink())
                            .hover(|style| style.text_color(theme::nn_cyan()))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .on_click({
                                let weak = weak.clone();
                                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    if let Some(view) = weak.upgrade() {
                                        view.update(cx, |v, cx| {
                                            v.start_review(index, cx);
                                        });
                                    }
                                    cx.stop_propagation();
                                }
                            })
                            .child("Review"),
                    );
                if !item.open {
                    return div().child(header);
                }
                // Unfolded: the file rows, then the one open file's diff.
                let open_file = chat.open_diff_file.get(&index).copied();
                let mut card = div()
                    .w_full()
                    // Design task step 5: the unfolded file-changes card is a
                    // HUD card — square corners, 1 px line border, the card
                    // surface, and cyan corners (added as its last child).
                    .relative()
                    .border_1()
                    .border_color(theme::nn_line())
                    .bg(theme::nn_card())
                    .px_4()
                    .pb_1()
                    .child(header)
                    .child(
                        div()
                            .px_6()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(changes.files.iter().enumerate().map(|(file_index, file)| {
                                let status_color = match file.status {
                                    state::FileChangeStatus::Added => theme::nn_diff_add_fg(),
                                    state::FileChangeStatus::Deleted => theme::nn_diff_del_fg(),
                                    state::FileChangeStatus::Modified => theme::nn_amber(),
                                    state::FileChangeStatus::Renamed => theme::nn_cyan(),
                                };
                                let path = match &file.old_path {
                                    Some(old) if old != &file.path => {
                                        format!("{old} → {}", file.path)
                                    }
                                    _ => file.path.clone(),
                                };
                                // File panel task (Juan 2026-12-24): the
                                // file's path gets its own click — pointer
                                // cursor, underlined and cyan on hover — and
                                // opens the file beside the chat at line 1,
                                // joined to the session's folder, with the
                                // first edit of the card's diff as `at`
                                // (None for an Added file), found inside the
                                // click and never while the row is drawn.
                                // The click stops here, so the row does not
                                // also unfold the diff. A Deleted file keeps
                                // the plain path; a renamed file opens its
                                // new path.
                                let path_el: AnyElement =
                                    if file.status == state::FileChangeStatus::Deleted {
                                        div()
                                            .font_family(theme::MONO)
                                            .text_color(theme::nn_ink())
                                            .child(path)
                                            .into_any_element()
                                    } else {
                                        div()
                                            .id(format!(
                                                "changes-file-{index}-{file_index}-open"
                                            ))
                                            .font_family(theme::MONO)
                                            .text_color(theme::nn_ink())
                                            .cursor_pointer()
                                            .hover(|style| {
                                                style
                                                    .text_color(theme::nn_cyan())
                                                    .underline()
                                            })
                                            .on_click({
                                                let weak = weak.clone();
                                                let file_path = file.path.clone();
                                                let file_diff = file.diff.clone();
                                                let is_added =
                                                    file.status == state::FileChangeStatus::Added;
                                                move |_: &ClickEvent,
                                                      _: &mut Window,
                                                      cx: &mut App| {
                                                    cx.stop_propagation();
                                                    if let Some(view) = weak.upgrade() {
                                                        view.update(cx, |view, cx| {
                                                            let cwd = view
                                                                .active_chat()
                                                                .map(|chat| chat.state.cwd.clone())
                                                                .unwrap_or_default();
                                                            let at = if is_added {
                                                                None
                                                            } else {
                                                                state::edits_from_diff(&file_diff)
                                                                    .into_iter()
                                                                    .next()
                                                            };
                                                            view.open_file(
                                                                state::join_with_cwd(
                                                                    &cwd, &file_path,
                                                                ),
                                                                1,
                                                                at,
                                                                cx,
                                                            );
                                                        });
                                                    }
                                                }
                                            })
                                            .child(path)
                                            .into_any_element()
                                    };
                                let row = div()
                                    .id(format!("changes-file-{index}-{file_index}"))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .text_sm()
                                    // The row takes the full width, so the
                                    // empty space at its right also unfolds
                                    // the diff.
                                    .w_full()
                                    .cursor_pointer()
                                    .on_click({
                                        let weak = weak.clone();
                                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                            if let Some(view) = weak.upgrade() {
                                                view.update(cx, |v, cx| {
                                                    v.toggle_diff_file(index, file_index, cx);
                                                });
                                            }
                                        }
                                    })
                                    .child(
                                        div()
                                            .text_color(status_color)
                                            .child(file.status.marker().to_string()),
                                    )
                                    .child(path_el)
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_color(theme::nn_diff_add_fg())
                                                    .child(format!("+{}", file.added)),
                                            )
                                            .child(
                                                div()
                                                    .text_color(theme::nn_diff_del_fg())
                                                    .child(format!("-{}", file.removed)),
                                            ),
                                    );
                                // The open file's diff sits under its row.
                                if open_file == Some(file_index) {
                                    div()
                                        .flex()
                                        .flex_col()
                                        .child(row)
                                        .child(diff_block(file))
                                        .into_any_element()
                                } else {
                                    row.into_any_element()
                                }
                            })),
                    );
                // The cut marks: the server caps the file list and the total
                // size; say so plainly when a cap bit.
                if changes.files_cut || changes.total_cut {
                    let mut note = String::new();
                    if changes.files_cut {
                        note.push_str("the file list is cut — showing the first ");
                        note.push_str(&n.to_string());
                    }
                    if changes.total_cut {
                        if !note.is_empty() {
                            note.push_str("; ");
                        }
                        note.push_str("some diffs are cut for size");
                    }
                    card = card.child(
                        div()
                            .px_6()
                            .pt_1()
                            .text_sm()
                            .text_color(tokens.colors.muted_foreground)
                            .child(format!("… {note}")),
                    );
                }
                // Design task step 5: the cyan HUD corners close the card.
                card = card.child(theme::hud_corners());
                div().child(card)
            }
            // Two-agent turns: the step's line, with the look of the
            // folded step runs — marker, agent, word, title, and the
            // time it took, or a running mark while it runs. An open
            // step draws its inner work under the line. Two-agent turns,
            // chat task: when this item is the first of a pair of adjacent
            // open steps of different agents, one row draws both blocks —
            // side by side when the reading column is wide enough, stacked
            // when narrow. The pair's second row is hidden (row_mark), so
            // nothing draws twice.
            ItemKind::AgentStep => {
                let paired = self
                    .pair_at(&chat.state, index)
                    .filter(|&(first, _)| first == index);
                match paired {
                    Some((first, second)) => {
                        div().child(self.render_agent_pair(first, second, weak, cx))
                    }
                    None => div().child(self.render_agent_step(index, weak, cx)),
                }
            }
        }
    }

    /// One agent step: its line, and — while the step runs, or when
    /// the person opened it — its inner rows under a thin left border
    /// in the agent's colour, drawn with the shared row functions. A
    /// running block shows only its last rows; the rest sit behind an
    /// "N earlier rows" line. A step with no inner rows has only its
    /// line and no click.
    fn render_agent_step(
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
        let title = step.title.clone();
        let running = step.running;
        let open = step.is_open();
        let inner_items = step.inner.items.clone();
        let window_start = step.inner_window_start();
        let earlier = step.earlier_inner_rows();
        let show_all = step.show_all;
        let has_inner = !inner_items.is_empty();
        let agent_color = match agent.as_str() {
            "A" => theme::nn_cyan(),
            "B" => theme::nn_magenta(),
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

    /// Two-agent turns, chat task: the paired row. Two adjacent open
    /// steps of different agents draw in one row — side by side, two
    /// equal halves (`flex_1`, basis 0, `min_w_0`, `overflow_hidden`),
    /// the agent-name-first block on the left — when the reading column
    /// is wide enough (`pair_side_by_side`), stacked, first block on top,
    /// when narrow. Each half is the step's own `render_agent_step`,
    /// unchanged; a long line clips inside its half and never pushes the
    /// other. The wrapper carries the `agent-pair-{first}-{second}`
    /// probe.
    fn render_agent_pair(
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

    /// Shared row drawing: the main chat and the agent blocks call
    /// these with the row's address. `chat` is read through the
    /// address, so the same row draws the same way in both places.
    fn render_reasoning_row(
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
    fn render_text_row(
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
    fn render_tool_row(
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
                    .into_any_element(),
                None => div()
                    .flex_1()
                    .min_w_0()
                    .text_color(theme::nn_dim_ink())
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(argument)
                    .into_any_element(),
            };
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
                        .child(argument_row),
                ).into_any_element()
    }

    /// Toggle a thinking row's preview, in the main chat or inside an
    /// agent step.
    pub(crate) fn toggle_reasoning_addr(&mut self, addr: RowAddr, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            match addr {
                RowAddr::Main(index) => chat.state.toggle_reasoning(index),
                RowAddr::Step { step, inner } => {
                    if let Some(agent_step) = chat.state.agent_step_mut(step) {
                        agent_step.inner.toggle_reasoning(inner);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Fold or unfold a grouped run, in the main chat or inside an
    /// agent step.
    pub(crate) fn toggle_step_run_addr(&mut self, addr: RowAddr, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            match addr {
                RowAddr::Main(index) => {
                    chat.state.toggle_step_run(index);
                }
                RowAddr::Step { step, inner } => {
                    if let Some(agent_step) = chat.state.agent_step_mut(step) {
                        agent_step.inner.toggle_step_run(inner);
                    }
                }
            }
        }
        cx.notify();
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

    /// Piece 11: fold or unfold the file-changes card at `index`.
    pub(crate) fn toggle_changes_card(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            chat.state.toggle_changes_card(index);
        }
        cx.notify();
    }

    /// Piece 11: unfold one file's diff inside the card at `item_index`.
    /// Clicking the file whose diff is already open closes it; clicking a
    /// different file switches to it. A card shows one diff at a time, so
    /// scrolling a large diff stays cheap.
    pub(crate) fn toggle_diff_file(&mut self, item_index: usize, file_index: usize, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            let open = chat.open_diff_file.entry(item_index).or_insert(file_index);
            if *open == file_index {
                chat.open_diff_file.remove(&item_index);
            } else {
                *open = file_index;
            }
        }
        cx.notify();
    }

}

/// Row spacing, defined once (Juan 2026-12-18): 4 px between consecutive
/// tool/reasoning rows; 12 px around text blocks (assistant markdown) and
/// user messages. Returns the top margin for the item at `index`; the first
/// row sits flush against the top of the scroller.
pub(crate) fn row_gap(items: &[Item], index: usize) -> Pixels {
    if index == 0 || index >= items.len() {
        return px(0.);
    }
    let prev = items[index - 1].kind;
    let cur = items[index].kind;
    // Design task step 3: 24 px before a user message, 16 px around
    // assistant text, 4 px between tool and reasoning rows.
    if matches!(cur, ItemKind::User) {
        return theme::SP_XL;
    }
    if matches!(cur, ItemKind::AssistantText) || matches!(prev, ItemKind::AssistantText) {
        return theme::SP_LG;
    }
    theme::SP_XS
}

/// First non-empty line of `text`, truncated for the collapsed row.
pub(crate) fn first_line_preview(text: &str, max_chars: usize) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut out: String = line.trim().chars().take(max_chars).collect();
    if line.trim().chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// The assistant text view's style (design task step 1): fenced code renders
/// in JetBrains Mono at 13 px. Every other `TextViewStyle` field is left at
/// its default — the kit folds them onto the active theme, so an untouched
/// field keeps its themed value. STEP 3 extends this with the paragraph gap
/// and the list markers.
pub(crate) fn text_view_style() -> TextViewStyle {
    TextViewStyle::default()
        // Design task step 3: the paragraph gap is set through the kit's
        // TextViewStyle (never by patching the kit), a touch tighter than the
        // 0.75 rem default for a cleaner reading column.
        .paragraph_gap(rems(0.5))
        .code_block(
            StyleRefinement::default()
                .font_family(theme::MONO)
                .text_size(px(13.)),
        )
        // Juan 2026-12-22: markdown tables rendered on the near-black theme
        // surface. The table frame sits on the card colour and the header row
        // is one step lighter, both through the kit's TextViewStyle refinements
        // (never by patching the kit). The container background is painted from
        // `table_background().unwrap_or(surface)` then refined by `style.table()`,
        // so the refinement's background wins; the header row takes
        // `style.table_head()`'s background over the themed one.
        .table(StyleRefinement::default().bg(theme::nn_card_solid()))
        .table_head(StyleRefinement::default().bg(theme::nn_table_head()))
}

/// Piece 11: one file's diff as coloured monospace lines. A line starting
/// `+` is added (green on its tint), `-` removed (red on its tint), anything
/// else — context, hunk headers, file headers — neutral. A binary file has no
/// diff to show. The server caps each diff at 400 lines, so the block is
/// bounded and only the one open file's diff is ever rendered.
pub(crate) fn diff_block(file: &state::FileChange) -> impl IntoElement {
    if file.binary {
        return div()
            .px_2()
            .text_sm()
            .text_color(theme::nn_dim_ink())
            .child("(binary file — no diff)");
    }
    if file.diff.trim().is_empty() {
        return div();
    }
    div()
        .px_2()
        .py_1()
        .font_family(theme::MONO)
        .text_sm()
        .flex()
        .flex_col()
        .children(file.diff.lines().map(|line| {
            let (fg, bg) = if line.starts_with('+') {
                (theme::nn_diff_add_fg(), theme::nn_diff_add_bg())
            } else if line.starts_with('-') {
                (theme::nn_diff_del_fg(), theme::nn_diff_del_bg())
            } else {
                (theme::nn_dim_ink(), theme::nn_card_solid())
            };
            div()
                .w_full()
                .px_2()
                .text_color(fg)
                .bg(bg)
                .child(line.to_string())
                .into_any_element()
        }))
}

/// The user bubble's text with every `@` mention painted cyan. With no mention
/// it is one ink run, laid out exactly as before mentions existed.
fn user_message_text(text: &str) -> AnyElement {
    let ranges = crate::mentions::mention_ranges(text);
    if ranges.is_empty() {
        return div()
            .text_sm()
            .text_color(theme::nn_ink())
            .child(text.to_string())
            .into_any_element();
    }
    let mut spans: Vec<AnyElement> = Vec::new();
    let mut last = 0usize;
    for range in &ranges {
        if let Some(plain) = text.get(last..range.start) {
            if !plain.is_empty() {
                spans.push(mention_span(plain, false));
            }
        }
        if let Some(mention) = text.get(range.clone()) {
            spans.push(mention_span(mention, true));
        }
        last = range.end;
    }
    if let Some(plain) = text.get(last..) {
        if !plain.is_empty() {
            spans.push(mention_span(plain, false));
        }
    }
    div()
        .text_sm()
        .flex()
        .flex_row()
        .flex_wrap()
        .children(spans)
        .into_any_element()
}

/// One span of the user bubble's text: a mention in cyan, everything else in
/// ink. Segments keep their surrounding whitespace so the words do not run
/// together (the transcript's tool rows space themselves the same way).
fn mention_span(text: &str, cyan: bool) -> AnyElement {
    let color = if cyan {
        theme::nn_cyan()
    } else {
        theme::nn_ink()
    };
    div()
        .text_color(color)
        .child(text.to_string())
        .into_any_element()
}
