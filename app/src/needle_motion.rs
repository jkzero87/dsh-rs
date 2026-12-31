//! The motion of the needle: the needle loop and its ticks, the target and the live rates, the refreshes, the sweep and the top check.
use super::*;

impl ChatView {

    /// The 2026-12-26 task: start the needle loop — one loop on
    /// `cx.background_executor().timer(NEEDLE_TICK)` that advances the
    /// needle and calls `cx.notify()`, with a generation as
    /// [`ChatView::ensure_tick`] has: a superseded loop exits at its next
    /// wake, so at most one loop is ever notifying. It starts when a turn
    /// starts, when the target changes or with the sweep; it exits when
    /// there is no live rate, no sweep and the needle is still — `abs(
    /// target - x) < 0.3` and `abs(v) < 0.5` — also while a turn runs;
    /// the next delta starts it again. Then `x = target, v = 0`. No loop
    /// may be alive while the needle is still.
    pub(super) fn ensure_needle_loop(&mut self, cx: &mut Context<Self>) {
        self.needle_generation += 1;
        self.needle_loop_alive = true;
        // The yin-yang task: the loop's first tick starts the angle's time
        // from here, so a restart after idle cannot jump the symbol.
        self.yinyang_last = None;
        let generation = self.needle_generation;
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(NEEDLE_TICK).await;
                let keep = this
                    .update(cx, |view, cx| view.needle_tick(generation, cx))
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
        })
        .detach();
    }

    /// One wake of the needle loop: advance the needle toward its target
    /// over the real elapsed time with the mode's spring — Sweep while
    /// the ignition sweep runs, else Writing with a live rate, else Rest
    /// — refresh the number, and tell whether the loop must keep running.
    /// `false` — the loop exits — when its generation went stale, or when
    /// there is no live rate, no sweep and the needle is still:
    /// `abs(target - x) < 0.3` and `abs(v) < 0.5` — also while a turn
    /// runs; the next delta starts it again. Then `x = target, v = 0` and
    /// no loop is left alive.
    fn needle_tick(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        if generation != self.needle_generation {
            // Stopped, or superseded by a newer loop.
            return false;
        }
        let now = Instant::now();
        let target = self.needle_target(now);
        // The dock task: the second needle's target — the second open
        // agent's live rate, 0 with none; 0 outside a pair turn (the
        // needle rests at 0, as today's needle rests at rate 0).
        let pair = self.pair_live_rates(now);
        let target_b = pair.map_or(0.0, |(_, b)| b.unwrap_or(0.0));
        // The 2026-12-26 task: the mode picks the spring — Sweep while
        // the ignition sweep runs, else Writing with a live rate, else
        // Rest. The dock task: both needles advance with the same mode.
        let mode = if self.needle_sweep.is_some() {
            gauge::NeedleMode::Sweep
        } else if self.active_live_rate(now).is_some() {
            gauge::NeedleMode::Writing
        } else {
            gauge::NeedleMode::Rest
        };
        // `App::reduce_motion()` or the narrow dock: no motion — `x =
        // target`, no spring.
        if cx.reduce_motion() || self.dock_narrow {
            self.needle.x = target;
            self.needle.v = 0.0;
            self.needle_b.x = target_b;
            self.needle_b.v = 0.0;
        } else {
            let elapsed = now
                .checked_duration_since(self.needle_last)
                .unwrap_or_default();
            self.needle.advance(target, elapsed, mode);
            self.needle_b.advance(target_b, elapsed, mode);
        }
        self.needle_last = now;
        self.needle_last_target = target;
        // The yin-yang task (Juan 2026-12-28): the symbol's angle takes its
        // time from this tick — no timer or animation of its own. It advances
        // while a turn runs and motion is on, and stops where it is when the
        // work ends or under reduce motion. The ring and the texts never turn.
        let yin_elapsed = self
            .yinyang_last
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        self.yinyang_last = Some(now);
        let yin_running = self.active_running();
        let yin_motion = !cx.reduce_motion();
        self.yinyang_angle =
            yinyang::advance_angle(self.yinyang_angle, yin_elapsed, yin_running, yin_motion);
        // The dock task: during a pair turn both needles rest before the
        // loop exits — neither agent streams and both springs sit.
        let still = match pair {
            Some((live_a, live_b)) => {
                live_a.is_none()
                    && live_b.is_none()
                    && self.needle_sweep.is_none()
                    && (target - self.needle.x).abs() < 0.3
                    && self.needle.v.abs() < 0.5
                    && (target_b - self.needle_b.x).abs() < 0.3
                    && self.needle_b.v.abs() < 0.5
            }
            None => self.active_live_rate(now).is_none()
                && self.needle_sweep.is_none()
                && (target - self.needle.x).abs() < 0.3
                && self.needle.v.abs() < 0.5,
        };
        if still {
            self.needle.x = target;
            self.needle.v = 0.0;
            if pair.is_some() {
                self.needle_b.x = target_b;
                self.needle_b.v = 0.0;
            }
            self.needle_loop_alive = false;
        }
        self.refresh_needle_number(now, still);
        // The 2026-12-26 task: the needle rides its own view while it is
        // on top — the tick pushes the drawn values to that view and
        // notifies it, so the window behind (ChatView, cached) is reused
        // and one tick redraws only the needle. Off the top, ChatView
        // draws the whole gauge and the tick notifies it, exactly as
        // today.
        if self.needle_on_top_now {
            if let Some(needle) = self.needle_view.clone() {
                let (x, number) = (self.needle.x, self.needle_number);
                let live = self.active_live_rate(now);
                let tremble_amp = if cx.reduce_motion() {
                    0.0
                } else {
                    gauge::tremble_amplitude(live)
                };
                let tremble_t = self.needle_epoch.elapsed().as_secs_f32();
                // The dock task: the second needle's drawn value — its
                // spring's `x` plus the tremble, as today's drawn value;
                // `None` outside a pair turn, so the sibling draws
                // today's single needle.
                let needle_b =
                    pair.map(|_| self.needle_b.x + gauge::tremble(tremble_t, tremble_amp));
                // The yin-yang task: the tick pushes the angle it just
                // advanced, so the sibling draws the symbol turning —
                // ChatView, cached behind, never renders for it.
                let yin_angle = self.yinyang_angle;
                needle.update(cx, move |n, cx| {
                    n.x = x;
                    n.needle_b = needle_b;
                    n.number = number;
                    n.tremble_amp = tremble_amp;
                    n.tremble_t = tremble_t;
                    n.yinyang_angle = yin_angle;
                    cx.notify();
                });
            }
        } else {
            cx.notify();
        }
        !still
    }

    /// The 2026-12-26 task: the needle's target in tok/s — the sweep,
    /// else the live rate, else 0. The last finished step's rate is no
    /// longer a target: while the model is not writing the target is 0
    /// and the number shows 0 ("—" only while the session has no rate
    /// yet). The ignition sweep, when it runs, replaces the target: its
    /// target goes 0 -> 400 -> 0 in [`SWEEP_DURATION`], and a live rate
    /// that arrives during it ends it.
    pub(super) fn needle_target(&mut self, now: Instant) -> f32 {
        // A live rate that arrives during the sweep ends it; so does its
        // 1.2 s.
        if let Some(start) = self.needle_sweep {
            let live = self.active_live_rate(now);
            if live.is_some() || now.duration_since(start) >= SWEEP_DURATION {
                self.needle_sweep = None;
            }
        }
        if let Some(start) = self.needle_sweep {
            return sweep_target(now.duration_since(start).as_secs_f32());
        }
        // The dock task: during a two-agent turn needle A rests on its
        // own agent's rate — the second needle carries the second
        // agent's (the tick advances it). An agent with no live rate
        // rests at 0, as today's needle rests at rate 0.
        if let Some((live_a, _)) = self.pair_live_rates(now) {
            return live_a.unwrap_or(0.0);
        }
        let Some(chat) = self.active_chat() else {
            return 0.0;
        };
        chat.state.live_rate(now).unwrap_or(0.0)
    }

    /// The active session's live rate at `now` — `None` with no session.
    pub(super) fn active_live_rate(&self, now: Instant) -> Option<f32> {
        self.active_chat()?.state.live_rate(now)
    }

    /// The dock task: the two agents' live rates at `now` — the dock
    /// values are the turn's agents, A first and B second, each from its
    /// current step, so the red needle is A's rate and the white one
    /// B's, also when only one of them works (`None` for an agent the
    /// events give no rate). `None` when the active session shows no
    /// two-agent dock ([`pair_state::pair_dock_shown`]). With the gate
    /// open but no step open — between two steps or after the turn
    /// ended — `Some((None, None))`: both needle targets are 0 and
    /// [`ChatView::needle_tick`]'s still branch rests both needles at
    /// 0, so nothing animates because of the pair.
    pub(super) fn pair_live_rates(&self, now: Instant) -> Option<(Option<f32>, Option<f32>)> {
        let chat = self.active_chat()?;
        if !pair_state::pair_dock_shown(&chat.state) {
            return None;
        }
        if chat.state.pair_open.is_empty() {
            return Some((None, None));
        }
        let values = pair_state::open_agent_dock_values(&chat.state, now);
        Some((
            values.first().and_then(|v| v.speed),
            values.get(1).and_then(|v| v.speed),
        ))
    }

    /// The 2026-12-26 task: after a session event that can move the
    /// needle's target. The loop starts when a turn starts, when the
    /// target changes or with the sweep; it exits itself when there is no
    /// live rate, no sweep and the needle is still — also while a turn
    /// runs — so the next delta starts it again and no loop is left alive
    /// while the needle is still.
    pub(super) fn refresh_needle(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let target = self.needle_target(now);
        let target_moved = (target - self.needle_last_target).abs() > f32::EPSILON;
        self.needle_last_target = target;
        if self.needle_loop_alive {
            return;
        }
        if self.active_running() || self.needle_sweep.is_some() || target_moved {
            self.ensure_needle_loop(cx);
        }
    }

    /// The 2026-12-26 task: the number under the needle — with a live
    /// rate, the real rate (the target), as today; without one, and
    /// during the sweep, the needle's own `x`, rounded and without the
    /// tremble, so the number goes down with the needle to 0. It changes
    /// at most [`NEEDLE_NUMBER_INTERVAL`] (5 times a second); with no
    /// rate yet it reads "—" (`None`). `force` writes it now whatever
    /// the throttle — the loop's exit and a session's opening do.
    pub(super) fn refresh_needle_number(&mut self, now: Instant, force: bool) {
        if !force && now.duration_since(self.needle_number_at) < NEEDLE_NUMBER_INTERVAL {
            return;
        }
        self.needle_number_at = now;
        // The dock task: during a two-agent turn the number is the sum of
        // the two agents' rates — [`gauge::pair_number`]; "—" when
        // neither streams and no finished step gave the session a rate.
        if let Some((live_a, live_b)) = self.pair_live_rates(now) {
            let has_rate = live_a.is_some()
                || live_b.is_some()
                || self
                    .active_chat()
                    .is_some_and(|chat| chat.state.tok_per_s.is_some());
            self.needle_number = if !has_rate {
                None
            } else if let Some(sum) = gauge::pair_number(live_a, live_b) {
                Some(sum)
            } else {
                // Neither streams but a finished step gave the session a
                // rate: the number follows needle A's `x` down, as today.
                Some(self.needle.x.round().max(0.0) as u32)
            };
            return;
        }
        // With no rate yet — no live rate and no finished step — the
        // number reads "—".
        let has_rate = self
            .active_chat()
            .is_some_and(|chat| {
                chat.state.live_rate(now).is_some() || chat.state.tok_per_s.is_some()
            });
        self.needle_number = if !has_rate {
            None
        } else if let Some(live) = self.active_live_rate(now) {
            // Writing: the real rate — the target — as today.
            Some(live.round().max(0.0) as u32)
        } else {
            // No live rate — the needle falls (or the sweep runs): the
            // number follows its own `x`, rounded, down to 0.
            Some(self.needle.x.round().max(0.0) as u32)
        };
    }

    /// The 2026-12-26 task: start the ignition sweep — the needle's
    /// target goes 0 -> 400 -> 0 in [`SWEEP_DURATION`], then it follows
    /// its own target. A live rate that arrives during it ends it.
    pub(super) fn start_needle_sweep(&mut self, cx: &mut Context<Self>) {
        self.needle_sweep = Some(Instant::now());
        self.ensure_needle_loop(cx);
    }

    /// The 2026-12-26 task: whether the needle rides its own view — true
    /// only when the wide dock's gauge is on screen and nothing can cover
    /// it. False: no sibling view (the layout tests open the chat alone),
    /// the narrow dock (no gauge), an empty session (no dock), or anything
    /// drawn over the gauge — the settings panel, the row tooltip, the
    /// context detail, the file panel or the `@`/`/` popup. The component
    /// menus (the sidebar rows', the composer's) anchor to their buttons,
    /// away from the dock's right edge where the gauge stands, and the app
    /// has no dialogs; neither can reach the gauge.
    pub(super) fn needle_on_top(&self) -> bool {
        self.needle_view.is_some()
            && !self.dock_narrow
            && !self.active_items().is_empty()
            && !self.settings_open
            && self.row_tooltip.is_none()
            && !self.context_detail_open
            && self.file_panel.is_none()
            && !self.popup.is_open()
    }

}
