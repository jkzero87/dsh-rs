//! The close confirmation card (Juan 2026-12-31): every way of closing
//! the window — the title bar's close button, Alt+F4, the desktop's close —
//! goes through [`ChatView::request_close`], the one function. It closes
//! at once when no session runs or waits for an approval and the model is
//! off; otherwise the card stands over the window: the tasks the close
//! would stop, the model note, and the buttons. "Stop the model and
//! close" runs the model menu's stop (`model_control::stop` on
//! `chao_script`) on the background executor — the user just confirmed it,
//! so a running task does not block it — and the window closes when the
//! stop succeeds; a failure keeps the window open with the error.
//! Escape is Cancel; Cancel carries the focus, so Enter never closes by
//! accident; asking to close again while the card stands does nothing.

use super::*;

/// What the close card shows and is doing.
pub(super) struct CloseCard {
    /// The tasks the close would stop: every session running or waiting
    /// for an approval, as (session id, title), sorted by id — the sort
    /// keeps the card stable. At most 3 titles draw, then "and N more".
    pub tasks: Vec<(String, String)>,
    /// Whether the model is loaded: up, not answering, or a start under
    /// way. The card then keeps "Close, keep the model" and "Stop the
    /// model and close"; with the model off it keeps "Cancel" and "Close".
    pub model_loaded: bool,
    /// The phase of the card.
    pub phase: ClosePhase,
}

/// The close card's phase: asking, the stop under way, or the stop's
/// failure (the window stays open, the card shows the error).
pub(super) enum ClosePhase {
    Asking,
    Stopping,
    Failed(String),
}

impl ChatView {
    /// Whether the model is loaded for the card: the title status says up
    /// or not answering (a read that answers anything at all keeps the
    /// model on the cards), or a start is under way. No read yet is off —
    /// the window opens with no status and the first read lands at once.
    fn model_loaded(&self) -> bool {
        let loaded = self
            .title_status
            .as_ref()
            .is_some_and(|status| !matches!(status.model, title_status::ModelState::Off));
        loaded || matches!(self.model_action, Some(ModelAction::Starting(..)))
    }

    /// The tasks the close would stop, as (session id, title), sorted by
    /// id: every session running or waiting for an approval. The title is
    /// the sidebar row's label without its short prefix; a session with no
    /// row yet keeps "(no title)".
    fn close_tasks(&self) -> Vec<(String, String)> {
        let mut tasks: Vec<(String, String)> = self
            .sessions
            .iter()
            .filter(|(_, chat)| chat.running || chat.state.waiting_for_approval())
            .map(|(id, _)| {
                let title = self
                    .rows
                    .iter()
                    .find(|row| row.id == *id)
                    .map(|row| crate::sidebar::split_label_prefix(&row.label).1)
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| "(no title)".to_string());
                (id.clone(), title)
            })
            .collect();
        tasks.sort();
        tasks
    }

    /// The one close function (Juan 2026-12-31). Returns true when the
    /// window closes at once — nothing running, no approval waiting, the
    /// model off — and false when the confirmation card stands over the
    /// window (or already stands: asking again does nothing). Every close
    /// path — the title bar's close button and the platform's (Alt+F4, the
    /// desktop's close) — calls this.
    pub(crate) fn request_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.close_card.is_some() {
            // Asking to close again while the card is open does nothing.
            return false;
        }
        let tasks = self.close_tasks();
        let model_loaded = self.model_loaded();
        if tasks.is_empty() && !model_loaded {
            window.remove_window();
            return true;
        }
        self.close_card = Some(CloseCard {
            tasks,
            model_loaded,
            phase: ClosePhase::Asking,
        });
        // Cancel carries the focus, so Enter never closes by accident.
        window.focus(&self.close_cancel_focus, cx);
        cx.notify();
        false
    }

    /// Cancel: the card goes away and the window stays, everything as it
    /// was. Escape and the "Cancel" button both call it.
    pub(crate) fn close_cancel(&mut self, cx: &mut Context<Self>) {
        self.close_card = None;
        cx.notify();
    }

    /// "Close, keep the model" and "Close": the window closes at once,
    /// no script runs. The tasks the card named stop with the window —
    /// the client's Drop closes the server's stdin pipe — as today.
    pub(crate) fn close_keep_model(&mut self, window: &mut Window) {
        self.close_card = None;
        window.remove_window();
    }

    /// "Stop the model and close": the model menu's stop —
    /// `model_control::stop` on `chao_script` — on the background
    /// executor. It runs also while a task runs: the user just confirmed
    /// it. The card says "Stopping the model..." and the window closes
    /// when the stop succeeds; a failure keeps the window open, the card
    /// shows the error, and the model control keeps the failure as the
    /// menu's stop does. A start under way never stops: the button is
    /// disabled while it runs.
    pub(crate) fn close_stop_model(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self.close_card.as_mut() else {
            return;
        };
        if matches!(card.phase, ClosePhase::Stopping) {
            return;
        }
        // A start or a stop already under way — the menu's own — holds
        // the card's stop: no second run.
        if action_under_way(&self.model_action) {
            return;
        }
        card.phase = ClosePhase::Stopping;
        self.model_action = Some(ModelAction::Stopping);
        cx.notify();
        let script = model_control::chao_script();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move { model_control::stop(&script) })
                .await;
            match result {
                Ok(()) => {
                    let _ = this.update(cx, |view, cx| {
                        view.model_action = None;
                        view.close_card = None;
                        let handle = view.window_handle;
                        let _ = cx.update_window(handle, |_, window, _| {
                            window.remove_window()
                        });
                    });
                }
                Err(error) => {
                    // The stop failed: read the model state as the menu's
                    // stop does, then the card keeps the error and the
                    // window stays open.
                    let state = cx
                        .background_executor()
                        .spawn(async move { title_status::model_state() })
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        view.model_action = Some(ModelAction::Failed {
                            kind: FailedKind::Stop,
                            error: error.clone(),
                            state,
                        });
                        if let Some(card) = view.close_card.as_mut() {
                            card.phase = ClosePhase::Failed(error);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// The card over the window, `None` when it does not stand. Drawn
    /// like the app's cards: the opaque card on the neon line's edge, the
    /// title in the ink, the lines muted. The veil under it takes every
    /// click, so the chat behind never hears one.
    pub(crate) fn close_card_overlay(
        &self,
        weak: &WeakEntity<ChatView>,
        probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        text_probe: &Rc<RefCell<HashMap<String, String>>>,
    ) -> Option<AnyElement> {
        let card = self.close_card.as_ref()?;
        let starting = matches!(self.model_action, Some(ModelAction::Starting(..)));
        let mut lines: Vec<String> = Vec::new();
        lines.push("Close Rustia?".to_string());

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px_4()
            .py_4()
            .max_w(px(480.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme::nn_line())
            .bg(theme::nn_card_solid())
            .shadow(vec![BoxShadow::new(
                px(0.),
                px(0.),
                theme::nn_cyan().alpha(0.12),
            )
            .blur_radius(px(12.))])
            // Layout test: the card's painted bounds.
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("close-card".into(), bounds);
                }
            });

        let title = div()
            .text_size(px(18.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::nn_ink())
            .child("Close Rustia?");
        col = col.child(title);

        let muted_line = |text: String| {
            div()
                .text_sm()
                .text_color(theme::nn_bar_dim_ink())
                .child(text)
        };

        match &card.phase {
            ClosePhase::Stopping => {
                let stopping = "Stopping the model...".to_string();
                lines.push(stopping.clone());
                col = col.child(muted_line(stopping));
            }
            ClosePhase::Failed(error) => {
                let failed = format!("Could not stop the model: {error}");
                lines.push(failed.clone());
                col = col.child(
                    div()
                        .text_sm()
                        .text_color(theme::nn_magenta())
                        .child(failed),
                );
                col = col.child(self.close_card_buttons(weak, card, starting));
            }
            ClosePhase::Asking => {
                if !card.tasks.is_empty() {
                    let head = format!("This stops {} task(s):", card.tasks.len());
                    lines.push(head.clone());
                    col = col.child(muted_line(head));
                    for (_, title) in card.tasks.iter().take(3) {
                        lines.push(title.clone());
                        col = col.child(muted_line(title.clone()));
                    }
                    if card.tasks.len() > 3 {
                        let more = format!("and {} more", card.tasks.len() - 3);
                        lines.push(more.clone());
                        col = col.child(muted_line(more));
                    }
                }
                if card.model_loaded {
                    let note =
                        "The model stays loaded on the cards unless you stop it.".to_string();
                    lines.push(note.clone());
                    col = col.child(muted_line(note));
                }
                if starting {
                    let starting_line = "The model is still starting.".to_string();
                    lines.push(starting_line.clone());
                    col = col.child(muted_line(starting_line));
                }
                col = col.child(self.close_card_buttons(weak, card, starting));
            }
        }

        // The tests read the card's texts from here, one per line.
        let joined = lines.join("\n");
        let text_probe = text_probe.clone();
        col = col.on_prepaint(move |_, _, _| {
            text_probe
                .borrow_mut()
                .insert("close-card-text".into(), joined.clone());
        });

        let veil = div()
            .id("close-veil")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(rgb(0x000000)).alpha(0.35))
            // The veil takes every click: the chat behind never hears one.
            .on_click(|_: &ClickEvent, _: &mut Window, _: &mut App| {})
            .child(col);
        Some(veil.into_any_element())
    }

    /// The card's buttons: "Cancel" (the focus, so Enter never closes by
    /// accident), then the close buttons — "Close, keep the model" and
    /// "Stop the model and close" with the model loaded (the stop
    /// disabled while a start runs), "Cancel" and "Close" with it off.
    fn close_card_buttons(
        &self,
        weak: &WeakEntity<ChatView>,
        card: &CloseCard,
        starting: bool,
    ) -> Div {
        let mut buttons = div().flex().flex_row().gap(px(8.)).justify_end().pt(px(4.));
        let cancel_focus = self.close_cancel_focus.clone();
        let cancel_weak = weak.clone();
        buttons = buttons.child(
            Button::new("close-card-cancel")
                .label("Cancel")
                .secondary()
                .track_focus(&cancel_focus)
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = cancel_weak.upgrade() {
                        view.update(cx, |view, cx| {
                            view.close_cancel(cx);
                        });
                    }
                }),
        );
        if card.model_loaded {
            let close_weak = weak.clone();
            buttons = buttons.child(
                Button::new("close-card-close")
                    .label("Close, keep the model")
                    .primary()
                    .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        if let Some(view) = close_weak.upgrade() {
                            view.update(cx, |view, _| {
                                view.close_keep_model(window);
                            });
                        }
                    }),
            );
            let stop_weak = weak.clone();
            buttons = buttons.child(
                Button::new("close-card-stop")
                    .label("Stop the model and close")
                    .primary()
                    .when(starting, |this| this.disabled(true))
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = stop_weak.upgrade() {
                            view.update(cx, |view, cx| {
                                view.close_stop_model(cx);
                            });
                        }
                    }),
            );
        } else {
            let close_weak = weak.clone();
            buttons = buttons.child(
                Button::new("close-card-close")
                    .label("Close")
                    .primary()
                    .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        if let Some(view) = close_weak.upgrade() {
                            view.update(cx, |view, _| {
                                view.close_keep_model(window);
                            });
                        }
                    }),
            );
        }
        buttons
    }
}