//! The model's start and stop: the state notes, the start and the stop, the state store, the tick, the rust layout and the agents remount.
use super::*;

impl ChatView {

    /// The 2026-12-26 task: the ignition sweep's trigger. When
    /// title_status goes from a state that is not Up to Up — and it is
    /// not the first read since the window opened — the needle's target
    /// goes 0 -> 400 -> 0 in 1.2 s. The title status loop and the
    /// start/stop's [`ChatView::store_model_state`] both call this
    /// before they write `title_status.model`.
    pub(super) fn note_model_state(&mut self, model: &title_status::ModelState, cx: &mut Context<Self>) {
        let up = matches!(model, title_status::ModelState::Up { .. });
        let was_up = self
            .title_status
            .as_ref()
            .is_some_and(|status| matches!(status.model, title_status::ModelState::Up { .. }));
        // The first read since the window opened sets the baseline: the
        // window simply opens with the model up — no ignition to show.
        let first_read = self.title_status.is_none();
        if up && !was_up && !first_read {
            self.start_needle_sweep(cx);
        }
    }

    /// Model control task (Juan 2026-12-24): start the model with
    /// `engine`. Does nothing while an action is already under way; a
    /// [`ModelAction::Failed`] never blocks — the new action replaces it
    /// (Juan 2026-12-25). The blocking [`model_control::start`] runs on
    /// the background executor, never on the main thread; when it ends
    /// the view asks
    /// [`title_status::model_state`] once at once, stores it, clears the
    /// action or keeps it as [`ModelAction::Failed`], and notifies. While
    /// the action is [`ModelAction::Starting`] a 1 Hz tick moves the
    /// seconds.
    pub(super) fn start_model(&mut self, engine: Engine, cx: &mut Context<Self>) {
        if action_under_way(&self.model_action) {
            return;
        }
        self.model_action = Some(ModelAction::Starting(engine, Instant::now()));
        cx.notify();
        self.ensure_model_tick(cx);
        let script = engine.script();
        let log = model_control::start_log();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    model_control::start(
                        &script,
                        &log,
                        model_control::START_LIMIT,
                        &[],
                        model_control::Ready::Line,
                    )
                })
                .await;
            let model = cx
                .background_executor()
                .spawn(async move { title_status::model_state() })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = model.clone();
                view.store_model_state(model, cx);
                view.model_action = match result {
                    Ok(()) => None,
                    Err(error) => Some(ModelAction::Failed {
                        kind: FailedKind::Start,
                        error,
                        state,
                    }),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Model control task: stop the model with `$HOME/bin/chao`. Does
    /// nothing while an action is under way — a [`ModelAction::Failed`]
    /// never blocks — or while any session is running or waiting for an
    /// approval: the model serves those. The
    /// blocking [`model_control::stop`] runs on the background executor;
    /// when it ends the view asks [`title_status::model_state`] once at
    /// once, stores it, clears the action or keeps it as
    /// [`ModelAction::Failed`], and notifies.
    pub(super) fn stop_model(&mut self, cx: &mut Context<Self>) {
        if action_under_way(&self.model_action) {
            return;
        }
        if self
            .sessions
            .values()
            .any(|chat| chat.running || chat.state.waiting_for_approval())
        {
            return;
        }
        self.model_action = Some(ModelAction::Stopping);
        cx.notify();
        let script = model_control::chao_script();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move { model_control::stop(&script) })
                .await;
            let model = cx
                .background_executor()
                .spawn(async move { title_status::model_state() })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = model.clone();
                view.store_model_state(model, cx);
                view.model_action = match result {
                    Ok(()) => None,
                    Err(error) => Some(ModelAction::Failed {
                        kind: FailedKind::Stop,
                        error,
                        state,
                    }),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Store a fresh [`title_status::ModelState`] from a start's or stop's
    /// end. The title status loop also writes `title_status.model` every
    /// five seconds; this writes it at once, so the control reflects the
    /// change without waiting for the next loop.
    fn store_model_state(&mut self, model: title_status::ModelState, cx: &mut Context<Self>) {
        // The 2026-12-26 task: the ignition sweep — a start's or stop's end
        // moving the model state not-Up -> Up sweeps the needle (there is
        // no first read here: `title_status` holds one).
        if self.title_status.is_some() {
            self.note_model_state(&model, cx);
        }
        if let Some(status) = &mut self.title_status {
            status.model = model;
        }
    }

    /// Model control task: the 1 Hz tick that moves the "Starting… N s"
    /// seconds. It exists only while the action is
    /// [`ModelAction::Starting`]; at its next wake a tick whose action is
    /// no longer Starting — or whose view is gone — exits, so at most one
    /// tick is ever notifying.
    fn ensure_model_tick(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.model_action, Some(ModelAction::Starting(..))) {
            return;
        }
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(TICK_INTERVAL).await;
                let keep = this
                    .update(cx, |view, cx| {
                        if matches!(view.model_action, Some(ModelAction::Starting(..))) {
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
        })
        .detach();
    }

    /// The menu's "Start Rust engine" (Juan 2026-12-29): it mounts the
    /// layout of the number shown — the switch's change, without the
    /// number's check. Basalt stays as it is, through `start_model`. The
    /// 2026-12-31 task: it does nothing while any session runs or waits
    /// for an approval — the model serves those — the same rule as
    /// `stop_model` and `set_agents`; the menu item is disabled then.
    pub(super) fn start_rust_layout(&mut self, cx: &mut Context<Self>) {
        if action_under_way(&self.model_action) {
            return;
        }
        if self
            .sessions
            .values()
            .any(|chat| chat.running || chat.state.waiting_for_approval())
        {
            return;
        }
        let agents = self.agents;
        self.remount_agents(agents, cx);
    }

    /// The agents change, as one action (Juan 2026-12-29): stop what is
    /// mounted, then start the layout of `agents`. A stop that fails never
    /// starts; a start that fails keeps its error as today and nothing
    /// retries. When the change ends — success or failure — the model
    /// state and `separate` are read at once, so the title bar and the
    /// switch do not wait for the next read, and the number follows what
    /// is mounted.
    pub(super) fn remount_agents(&mut self, agents: u8, cx: &mut Context<Self>) {
        if action_under_way(&self.model_action) {
            return;
        }
        let stop = model_control::chao_script();
        let log = model_control::start_log();
        let (script, env, ready) = agents_layout(agents);
        self.model_action = Some(ModelAction::Stopping);
        cx.notify();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let stop_result = cx
                .background_executor()
                .spawn(async move { model_control::stop(&stop) })
                .await;
            let result = match stop_result {
                Ok(()) => {
                    // The start phase: the seconds tick as a start's do.
                    let _ = this.update(cx, |view, cx| {
                        view.model_action = Some(ModelAction::Starting(
                            model_control::Engine::Rust,
                            Instant::now(),
                        ));
                        view.ensure_model_tick(cx);
                        cx.notify();
                    });
                    cx.background_executor()
                        .spawn(async move {
                            model_control::start(
                                &script,
                                &log,
                                model_control::START_LIMIT,
                                &env,
                                ready,
                            )
                        })
                        .await
                        .map_err(|error| (FailedKind::Start, error))
                }
                // The stop failed: do not start.
                Err(error) => Err((FailedKind::Stop, error)),
            };
            // When the change ends: the model state and `separate` are
            // read at once, the failure keeps its kind and error, and the
            // number follows what is mounted.
            let model = cx
                .background_executor()
                .spawn(async move { title_status::model_state() })
                .await;
            let separate = cx
                .background_executor()
                .spawn(async move { title_status::engine_apart() })
                .await;
            let _ = this.update(cx, |view, cx| {
                let number = agents_number(&model, separate, view.agents);
                let state = model.clone();
                view.store_model_state(model, cx);
                if let Some(status) = &mut view.title_status {
                    status.separate = separate;
                }
                view.model_action = match result {
                    Ok(()) => None,
                    Err((kind, error)) => Some(ModelAction::Failed { kind, error, state }),
                };
                view.agents = number;
                cx.notify();
            });
        })
        .detach();
    }

}
