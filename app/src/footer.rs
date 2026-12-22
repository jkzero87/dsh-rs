use super::*;
use gpui_kit::component::SemanticThemeTokens;

impl ChatView {

    pub(crate) fn status_text(&self) -> String {
        // The footer follows the session on screen (piece 10 step 4b): its
        // status, its elapsed seconds. A background session's status updates
        // its row's dot only. Piece 10 step 6b: the folder leaves the
        // footer — the title bar and the composer card already show it. A
        // session with messages shows status and model; an empty session
        // hides the footer while the status is idle and shows only the
        // status text while connecting, stopped or in error.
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

    pub(crate) fn footer(&self, empty_session: bool, tokens: &SemanticThemeTokens, probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>, text_probe: Rc<RefCell<HashMap<String, String>>>) -> Option<Div> {
        let status_text = self.status_text();
        let elapsed_s = if self.active_running() {
            self.active_started().map(|t| t.elapsed().as_secs())
        } else {
            None
        };
        let footer_idle_and_empty = empty_session
            && self.initialized
            && self
                .active_chat()
                .is_none_or(|chat| {
                    chat.state.error.is_none()
                        && !chat.state.waiting_for_approval()
                        && matches!(chat.state.status, Status::Idle)
                });
        // Piece 10 step 7: the footer is built as parts — status and elapsed
        // seconds, the step count (only while the turn runs), the context
        // window use (in thousands, amber from 80 %), the cache share, the
        // token rate and the model — joined by `·`. A part with no value is
        // left out. The pure builder lives in state.rs; the whole line lands
        // in the text probe so the layout tests can read it. One line always:
        // nowrap and clipped at the right edge.
        let (step, context_tokens, cache_percent, tok_per_s, avg_tok_per_s) = self
            .active_chat()
            .map(|chat| {
                (
                    chat.state.step,
                    chat.state.context_tokens,
                    chat.state.cache_percent,
                    chat.state.tok_per_s,
                    chat.state.avg_tok_per_s(),
                )
            })
            .unwrap_or((0, None, None, None, None));
        // Piece: background commands — the active session's jobs still
        // running, for the footer's "N job running" part.
        let running_jobs = self
            .active_chat()
            .map(|chat| chat.state.running_jobs)
            .unwrap_or(0);
        let footer_parts = if empty_session {
            Vec::new()
        } else {
            state::footer_parts(
                &status_text,
                elapsed_s,
                self.active_running(),
                step,
                context_tokens,
                cache_percent,
                tok_per_s,
                avg_tok_per_s,
                CONTEXT_WINDOW,
                MODEL,
                running_jobs,
            )
        };
        let footer = if footer_idle_and_empty {
            None
        } else {
            let line = if empty_session {
                status_text.clone()
            } else {
                state::footer_text(
                    &status_text,
                    elapsed_s,
                    self.active_running(),
                    step,
                    context_tokens,
                    cache_percent,
                    tok_per_s,
                    avg_tok_per_s,
                    CONTEXT_WINDOW,
                    MODEL,
                    running_jobs,
                )
            };
            text_probe.borrow_mut().insert("footer".into(), line);
            let mut footer = div().flex().flex_row()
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
                });
            if empty_session {
                footer = footer.child(status_text);
            } else {
                let mut first = true;
                for part in footer_parts {
                    if !first {
                        footer = footer.child("·");
                    }
                    first = false;
                    footer = footer.child(if part.amber {
                        div().text_color(theme::nn_amber()).child(part.text)
                    } else {
                        div().child(part.text)
                    });
                }
            }
            Some(footer)
        };

        footer
    }

}
