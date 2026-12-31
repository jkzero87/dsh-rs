//! The pulse: the session/pulse ask loop, its wakes, the lamp's state and the Dead notice.
use super::*;

impl ChatView {

    /// The 2026-12-26 task (repaired): restart the lamp for a new cycle —
    /// called where a turn starts to run and at the end of
    /// [`ChatView::activate`]. It clears the answer and the in-flight mark,
    /// sets the start time to now (the age of "no answer" counts from it
    /// while there is no answer — the first version kept the old answer or
    /// the old ask time, so a new turn showed Dead for a moment) and
    /// raises the generation, so an earlier cycle's loop exits at its next
    /// wake (the generation works as [`ChatView::ensure_tick`]'s). Then,
    /// if the active session runs — returning to a session that runs must
    /// not leave no loop asking — it asks at once and every
    /// [`pulse::PULSE_INTERVAL`]. [`ChatView::stop_pulse_loop`] retires
    /// the loop when the session does not run or the engine died.
    pub(super) fn restart_pulse(&mut self, cx: &mut Context<Self>) {
        self.pulse_answer = None;
        self.pulse_in_flight = false;
        self.pulse_started = Some(Instant::now());
        self.pulse_last_state = None;
        self.pulse_generation += 1;
        if !self.active_running() {
            return;
        }
        self.pulse_ask();
        let generation = self.pulse_generation;
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(pulse::PULSE_INTERVAL).await;
                let keep = this
                    .update(cx, |view, cx| view.pulse_wake(generation, cx))
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
        })
        .detach();
    }

    /// One `session/pulse` ask for the active session: the in-flight mark
    /// and the pending request. The generation rides along, so an answer
    /// of an older generation or of another session is dropped where the
    /// answer arrives.
    fn pulse_ask(&mut self) {
        self.pulse_in_flight = true;
        if let Some(client) = &self.client {
            if let Some(session) = self.active.clone() {
                let id = client.request("session/pulse", json!({ "sessionId": session }));
                let generation = self.pulse_generation;
                self.pending_requests.insert(id, PendingRequest::Pulse { session, generation });
            }
        }
    }

    /// Retire the lamp's ask loop: the session does not run, or the engine
    /// died. Any in-flight ask exits at its next wake; its answer, when it
    /// comes, feeds the lamp as any answer does.
    pub(super) fn stop_pulse_loop(&mut self) {
        self.pulse_generation += 1;
    }

    /// One wake of the lamp's ask loop: while the generation is current
    /// and the active session runs, ask `session/pulse` — one request at a
    /// time — then note the lamp's state. The 2026-12-26 repair: a hung
    /// engine sends nothing, so the answer path never runs for NoAnswer —
    /// every wake calls [`ChatView::pulse_note_dead`] and notifies the
    /// view when the state changed. Returns false when the loop must exit:
    /// superseded, or the session no longer runs.
    pub(super) fn pulse_wake(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        if self.pulse_generation != generation || self.engine_died {
            return false;
        }
        if !self.active_running() {
            return false;
        }
        if !self.pulse_in_flight {
            self.pulse_ask();
        }
        let state = self.pulse_state();
        let changed = self.pulse_last_state != Some(state);
        self.pulse_last_state = Some(state);
        self.pulse_note_dead(state, cx);
        if changed {
            cx.notify();
        }
        true
    }

    /// The 2026-12-26 task (repaired): the lamp's time inputs — the last
    /// answer and its age. The age of "no answer" counts from the last
    /// answer while there is one, and from the cycle's start time
    /// ([`ChatView::restart_pulse`]) while there is none.
    pub(super) fn pulse_answer_age(&self) -> (Option<&pulse::PulseAnswer>, Option<Duration>) {
        let (answer, at) = match &self.pulse_answer {
            Some(pair) => (Some(&pair.0), Some(pair.1)),
            None => (None, None),
        };
        let age = match at {
            Some(at) => Some(at.elapsed()),
            None => self.pulse_started.map(|start| start.elapsed()),
        };
        (answer, age)
    }

    /// The 2026-12-26 task: the lamp's state right now — the last answer,
    /// its age, the model server's state, the approval wait and the
    /// engine's death become one of the states ([`pulse::lamp_state`]).
    /// The 2026-12-26 task: then Failed — no turn runs and the session on
    /// screen's last turn ended with an error: [`pulse::LampState::Idle`]
    /// becomes [`pulse::LampState::Failed`] on the session's own flag. It
    /// belongs to the session on screen — changing session shows that
    /// session's own state — and it ends when the next turn starts: a
    /// running turn never reaches the promotion, and `turn/start` clears
    /// the flag.
    pub(super) fn pulse_state(&self) -> pulse::LampState {
        let (answer, age) = self.pulse_answer_age();
        let model = self
            .title_status
            .as_ref()
            .map(|status| &status.model);
        let approval_waits = self
            .active_chat()
            .is_some_and(|chat| chat.state.waiting_for_approval());
        let state =
            pulse::lamp_state(answer, age, self.active_running(), model, approval_waits, self.engine_died);
        if state == pulse::LampState::Idle
            && self
                .active_chat()
                .is_some_and(|chat| chat.state.last_turn_failed)
        {
            return pulse::LampState::Failed;
        }
        state
    }

    /// The 2026-12-26 task: the error text Failed's sentence carries — a
    /// line of the error that ended the last turn. The 2026-12-30 task:
    /// when the text has a line that starts with "stopped: " — the clear
    /// stop of a broken request — that line wins; without one, the first
    /// line stands as today. It comes from the transcript's own line:
    /// turn/end pushed "error: <message>" as a muted notice (state.rs), so
    /// the view reads that notice back — the last one, backwards. A
    /// session opened from its log folds the same events, so the line
    /// reads the same wherever the session was opened. `None` when the
    /// transcript holds no error notice; [`pulse::failed_sentence`] then
    /// stands alone.
    pub(super) fn failed_error_line(&self) -> Option<String> {
        let text = self.active_chat()?.state.items.iter().rev().find_map(|item| {
            (item.kind == ItemKind::Notice && item.text.starts_with("error"))
                .then_some(item.text.as_str())
        })?;
        let rest = text.strip_prefix("error:").map(str::trim).unwrap_or("");
        let line = rest
            .lines()
            .find(|line| line.starts_with("stopped: "))
            .or_else(|| rest.lines().next())
            .unwrap_or("");
        Some(line.to_string())
    }

    /// The 2026-12-26 task: note the lamp's state after every answer and
    /// event — the beat's bookkeeping. Alive clears the Dead flag (so a
    /// later Dead notifies again); a state that became Dead notifies once
    /// through [`ChatView::notify`], with the lamp's own sentence.
    pub(super) fn pulse_note_dead(&mut self, state: pulse::LampState, cx: &mut Context<Self>) {
        if state == pulse::LampState::Alive {
            self.pulse_dead_notified = false;
            return;
        }
        if !matches!(state, pulse::LampState::Dead(_)) || self.pulse_dead_notified {
            return;
        }
        self.pulse_dead_notified = true;
        let (answer, age) = self.pulse_answer_age();
        // Failed never reaches here — the failed turn already has its
        // notification — so the error line is `None`.
        let sentence = pulse::lamp_tooltip(&state, answer, age, None);
        self.notify(NotifyEvent::LampDead { sentence }, cx);
    }

}
