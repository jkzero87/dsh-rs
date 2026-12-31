use super::*;

mod responses;

impl ChatView {

    /// Fold one server message into the state. Returns whether a new
    /// pending approval card appeared, so the pump can raise the window's
    /// attention hint for it.
    pub(crate) fn on_server_msg(&mut self, msg: ServerMsg, cx: &mut Context<Self>) -> bool {
        match msg {
            ServerMsg::Response { id, result, error } => {
                if id == self.init_id {
                    self.initialized = error.is_none();
                    if let Some(active) = self.active.clone() {
                        let ch = {
                            let chat = self.ensure_session(&active);
                            match error {
                                Some(e) => chat.state.apply(AppMsg::Init(Err(e))),
                                None => {
                                    chat.state.apply(AppMsg::Init(Ok(result.unwrap_or_default())))
                                }
                            }
                        };
                        self.sync(&active, ch, cx);
                    }
                } else if let Some(pending) = self.pending_requests.remove(&id) {
                    match pending {
                        PendingRequest::Prompt { session } => {
                            self.on_prompt_response(&session, result, error, cx)
                        }
                        PendingRequest::Resume {
                            session,
                            text,
                            from_text_box,
                        } => {
                            self.on_resume_response(&session, text, from_text_box, error, cx)
                        }
                        PendingRequest::Events { session } => {
                            self.on_events_response(&session, result, error, cx)
                        }
                        PendingRequest::List { session } => {
                            self.on_list_response(result, cx, session.as_deref())
                        }
                        PendingRequest::Interrupt => {}
                        // The 2026-12-26 task: the "Send now" join's answer.
                        PendingRequest::Steer { session, text } => {
                            self.on_steer_response(&session, &text, result, error, cx)
                        }
                        // The Revoke ack needs no handling: the window drops
                        // its grant state when the button is clicked.
                        PendingRequest::Revoke => {}
                        PendingRequest::Compact { session } => {
                            self.on_compact_response(&session, result, error, cx)
                        }
                        PendingRequest::FileList { query } => {
                            self.on_file_list_response(query, result, error, cx)
                        }
                        // Sessions task STEP 3: the search field's answers
                        // (stale generations drop in the handler), the
                        // rename/archive acks (the fresh list follows) and
                        // the export's final path (one muted notice).
                        PendingRequest::SessionSearch { query, generation } => {
                            self.on_session_search_response(&query, generation, result, cx)
                        }
                        PendingRequest::SessionUpdate { session } => {
                            self.on_session_update_response(&session, result, error, cx)
                        }
                        PendingRequest::SessionExport { session } => {
                            self.on_export_response(&session, result, error, cx)
                        }
                        // "Go back" task: the fork's answer opens the copy.
                        PendingRequest::Fork { source, text } => {
                            self.on_fork_response(&source, text, result, error, cx)
                        }
                        // The 2026-12-26 task: the lamp's ask. The answer
                        // feeds the lamp and the beat; an error leaves the
                        // last answer in place — the age goes on counting
                        // and the lamp goes Dead when it passes the stale
                        // window.
                        // The 2026-12-26 repair: the ask carries its
                        // generation — an answer of an older generation (a
                        // cycle [`ChatView::restart_pulse`] superseded) or
                        // of another session must not change the state nor
                        // the in-flight mark.
                        PendingRequest::Pulse { session, generation } => {
                            let stale = generation != self.pulse_generation
                                || self
                                    .active
                                    .as_deref()
                                    .is_none_or(|cur| cur != session);
                            if !stale {
                                self.pulse_in_flight = false;
                                if let Some(result) = result {
                                    if let Some(answer) = pulse::PulseAnswer::parse(&result) {
                                        self.pulse_answer = Some((answer, Instant::now()));
                                    }
                                }
                                let state = self.pulse_state();
                                self.pulse_last_state = Some(state);
                                self.pulse_note_dead(state, cx);
                                cx.notify();
                                // The beat's second redraw: the glow goes
                                // back [`pulse::PULSE_GLOW`] later — no new
                                // animation loop, the lamp simply draws
                                // twice per answer.
                                cx.spawn(async move |this, cx: &mut AsyncApp| {
                                    cx.background_executor()
                                        .timer(pulse::PULSE_GLOW)
                                        .await;
                                    let _ = this.update(cx, |_view, cx| cx.notify());
                                })
                                .detach();
                            }
                        }
                    }
                }
                // Interrupt acks need no handling: the server ends the turn
                // with an `idle` status like any other end.
                false
            }
            ServerMsg::Notification { method, params } => {
                match method.as_str() {
                "session.status" => {
                    // Every notification carries the session it belongs to
                    // (piece 10 step 4b); without an id there is nothing to
                    // route.
                    let Some(raw) = params.get("sessionId").and_then(Value::as_str) else {
                        return false;
                    };
                    let session_id = raw.to_string();
                    let status = params
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let ch = {
                        let chat = self.ensure_session(&session_id);
                        match status.as_str() {
                            "running" => {
                                chat.running = true;
                                if chat.started.is_none() {
                                    chat.started = Some(Instant::now());
                                }
                            }
                            "idle" => {
                                chat.running = false;
                                chat.started = None;
                            }
                            _ => {}
                        }
                        chat.state.apply(AppMsg::Status(status.clone()))
                    };
                    match status.as_str() {
                        "running" => {
                            self.ensure_tick(cx);
                            // The 2026-12-26 task (repaired): the lamp's
                            // cycle restarts where a turn starts to run —
                            // the old answer or the old start time of the
                            // turn before must not count against it.
                            self.restart_pulse(cx);
                        }
                        "idle" => {
                            if !self.active_running() {
                                self.stop_tick();
                                self.stop_pulse_loop();
                            }
                            // Piece 10 step 7, rules 2 and 3: the queue lives
                            // in the window, not the engine. A failed turn
                            // returns the queue to the composer instead of
                            // dispatching; otherwise one queued message goes
                            // out per idle, in order, also for a session that
                            // is not on screen. A `prompt_id` still set means
                            // this idle is older than the prompt just sent
                            // (the server sends one after a resume), so
                            // nothing dispatches.
                            let failed = self
                                .sessions
                                .get(&session_id)
                                .is_some_and(|chat| chat.state.last_turn_failed);
                            if failed {
                                self.return_queue_to_draft(&session_id, None, cx);
                            } else if let Some(text) = self
                                .sessions
                                .get_mut(&session_id)
                                .and_then(|chat| {
                                    if !chat.queue.is_empty() && chat.prompt_id.is_none() {
                                        Some(chat.queue.remove(0))
                                    } else {
                                        None
                                    }
                                })
                            {
                                self.dispatch_queued(&session_id, &text, cx);
                            }
                            // Turn end (piece 10 step 4b): the sidebar list
                            // refreshes, no polling.
                            self.request_list(None);
                        }
                        _ => {}
                    }
                    self.sync(&session_id, ch, cx);
                }
                "session.event" => {
                    if let Some(env) = params.get("event") {
                        let Some(raw) = params.get("sessionId").and_then(Value::as_str) else {
                            return false;
                        };
                        let session_id = raw.to_string();
                        let (ch, started) = {
                            let chat = self.ensure_session(&session_id);
                            let ch = chat.state.apply(AppMsg::Event(env.clone()));
                            // The turn's start mark, read before the idle
                            // status clears it: `turn/end` precedes the idle
                            // on the wire (serve.rs `mark_idle`).
                            (ch, chat.started)
                        };
                        // Correction 1a, dock-polish task STEP 2: the
                        // sidebar list refreshes at the first
                        // `request/header` of every turn, once per turn.
                        // The log's order is turn/start, step/start,
                        // user/message, ..., request/header: at the first
                        // step the worker has not written the user message
                        // yet, so a list answer asked for then misses the
                        // running session. `request/header` is logged right
                        // after the user messages, so the answer asked for
                        // then holds the session while the turn runs. If
                        // the answer still misses it, the next `step/start`
                        // asks again — at most `MAX_TURN_LIST_ASKS` times
                        // per turn. `turn/end` arms the next turn.
                        match env
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                        {
                            "request/header" => {
                                if let Some(chat) = self.sessions.get_mut(&session_id) {
                                    if !chat.turn_list_refreshed {
                                        chat.turn_list_refreshed = true;
                                        chat.turn_list_attempts = 1;
                                        chat.turn_list_missing = false;
                                        self.request_list(Some(&session_id));
                                    }
                                }
                            }
                            "step/start" => {
                                if let Some(chat) = self.sessions.get_mut(&session_id) {
                                    if chat.turn_list_refreshed
                                        && chat.turn_list_missing
                                        && chat.turn_list_attempts < MAX_TURN_LIST_ASKS
                                    {
                                        chat.turn_list_attempts += 1;
                                        chat.turn_list_missing = false;
                                        self.request_list(Some(&session_id));
                                    }
                                }
                            }
                            "turn/end" => {
                                if let Some(chat) = self.sessions.get_mut(&session_id) {
                                    chat.turn_list_refreshed = false;
                                    chat.turn_list_missing = false;
                                    chat.turn_list_attempts = 0;
                                    // The 2026-12-26 task: the turn ended
                                    // with texts still joining — the engine
                                    // never took them. They go to the front
                                    // of the queue, in order, and leave with
                                    // the next idle.
                                    if !chat.joining.is_empty() {
                                        let joining = std::mem::take(&mut chat.joining);
                                        let mut queue = std::mem::take(&mut chat.queue);
                                        queue.splice(0..0, joining);
                                        chat.queue = queue;
                                    }
                                    // The optional automatic review: record
                                    // the turn's end — its number and whether
                                    // it ended well. The review starts from
                                    // whichever of this and `session.changes`
                                    // arrives second.
                                    let turn = env
                                        .get("data")
                                        .and_then(|data| data.get("turn"))
                                        .and_then(Value::as_u64)
                                        .unwrap_or(0);
                                    let kind = env
                                        .get("data")
                                        .and_then(|data| data.get("reason"))
                                        .and_then(|reason| reason.get("kind"))
                                        .and_then(Value::as_str)
                                        .unwrap_or_default();
                                    chat.auto_review_end_turn = turn;
                                    chat.auto_review_end_completed = kind == "completed";
                                }
                            }
                            _ => {}
                        }
                        // The 2026-12-26 task: a `user/message` the
                        // running turn logged for a join means the turn
                        // took the text: the joining row goes away — the
                        // event draws the bubble, as today.
                        if env.get("type").and_then(Value::as_str) == Some("user/message") {
                            let data = env.get("data");
                            let kind = data
                                .and_then(|data| data.get("source"))
                                .and_then(|source| source.get("kind"))
                                .and_then(Value::as_str);
                            if kind == Some("user") {
                                let text =
                                    join_event_text(data.and_then(|data| data.get("content")));
                                if let Some(chat) = self.sessions.get_mut(&session_id) {
                                    if let Some(pos) =
                                        chat.joining.iter().position(|t| t == &text)
                                    {
                                        chat.joining.remove(pos);
                                    }
                                }
                            }
                        }
                        self.sync(&session_id, ch, cx);
                        self.note_live_event(&session_id, env, started, cx);
                        // The optional automatic review: the `turn/end` may
                        // be the second of the two events, so try here too.
                        if env.get("type").and_then(Value::as_str) == Some("turn/end") {
                            self.maybe_start_auto_review(&session_id, cx);
                        }
                    }
                }
                // Piece 11: the turn's file changes. The notification carries
                // the session id and the change report; it lands at the end of
                // that session's transcript, where the turn just ended.
                "session.changes" => {
                    let Some(raw) = params.get("sessionId").and_then(Value::as_str) else {
                        return false;
                    };
                    let session_id = raw.to_string();
                    let ch = {
                        let chat = self.ensure_session(&session_id);
                        chat.state.apply(AppMsg::SessionChanges(params.clone()))
                    };
                    self.sync(&session_id, ch, cx);
                    // The optional automatic review: the card was added; try
                    // to start the review — this may be the second event.
                    self.maybe_start_auto_review(&session_id, cx);
                }
                "session.delta" => {
                    let Some(raw) = params.get("sessionId").and_then(Value::as_str) else {
                        return false;
                    };
                    let session_id = raw.to_string();
                    let step = params.get("step").and_then(Value::as_u64).unwrap_or(0);
                    let kind = params
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let text = params
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    // Two-agent turns: a delta with an agent goes to the
                    // inner state of that agent's open step (opening a plan
                    // step only when `task` is null). The inner text state
                    // is updated by `sync_agent_delta` alone, never the
                    // full `sync` for each delta.
                    if let Some(agent) = params
                        .get("agent")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        let task = params
                            .get("task")
                            .and_then(Value::as_u64)
                            .map(|n| n as usize);
                        let result = {
                            let chat = self.ensure_session(&session_id);
                            chat.state.apply_agent_delta(
                                agent,
                                task,
                                step,
                                &kind,
                                &text,
                                Instant::now(),
                            )
                        };
                        if let Some((step_index, ch, effect)) = result {
                            self.sync_agent_delta(&session_id, step_index, ch, effect, cx);
                        }
                    } else {
                        let (ch, effect) = {
                            let chat = self.ensure_session(&session_id);
                            chat.state.apply_delta(step, &kind, &text, Instant::now())
                        };
                        self.sync_delta(&session_id, ch, effect, cx);
                    }
                }
                _ => {}
                }
                false
            }
            ServerMsg::Request { id, method, params } => {
                // The one server-initiated request of this step: an
                // approval. The card lands at the end of that session's
                // transcript, where the tool call it guards is about to
                // appear; the answer goes back on the same id (piece 10
                // step 3). Session routing (piece 10 step 4b): a card that
                // lands in a session that is not on screen sets that row's
                // dot instead of scrolling the visible transcript.
                if method == "approval/request" {
                    let Some(raw) = params.get("sessionId").and_then(Value::as_str) else {
                        return false;
                    };
                    let session_id = raw.to_string();
                    // The command the notification would carry, read before
                    // `params` moves into the state: the request's target,
                    // never the call's arguments. The same goes for the
                    // turn-grant offer flag: missing or not a boolean means
                    // false.
                    let command = notify::approval_command(&params);
                    let can_grant_turn = params
                        .get("canGrantTurn")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let ch = {
                        let chat = self.ensure_session(&session_id);
                        chat.state.apply(AppMsg::ApprovalRequest { id, params })
                    };
                    let approval_shown = ch.approval_shown;
                    self.sync(&session_id, ch, cx);
                    if approval_shown {
                        let auto_approve = self
                            .sessions
                            .get(&session_id)
                            .is_some_and(|chat| chat.auto_approve);
                        if auto_approve && can_grant_turn {
                            // The session's permission selector is on
                            // "Auto" and the engine offers "Allow for this
                            // task": answer it by itself instead of waiting
                            // for the user.
                            self.auto_grant(&session_id, id, cx);
                            // Window task: the grant answered the card, so
                            // no attention hint rises for it.
                            return false;
                        }
                        // One notification per new card: a repeated
                        // request id does not set `approval_shown`, so
                        // the same ask never notifies twice.
                        self.notify(NotifyEvent::ApprovalNeeded { command }, cx);
                    }
                    // Window task: the card waits for Juan — the pump raises
                    // the window's attention hint for it.
                    return approval_shown;
                }
                false
            }
            ServerMsg::Died { reason } => {
                if let Some(client) = &self.client {
                    let tail = client.stderr_tail();
                    for chat in self.sessions.values_mut() {
                        chat.state.stderr_tail = tail.clone();
                    }
                }
                for chat in self.sessions.values_mut() {
                    chat.running = false;
                    chat.started = None;
                }
                self.stop_tick();
                // The 2026-12-26 task: the engine died — the lamp goes
                // Dead on the spot and notifies once (until Alive).
                self.engine_died = true;
                self.stop_pulse_loop();
                let state = self.pulse_state();
                self.pulse_note_dead(state, cx);
                // Piece 10 step 7 rule 5: the server is gone — every queue
                // returns to its composer (the on-screen one to the textarea,
                // hidden ones to their drafts). Nothing can dispatch anymore.
                let queued: Vec<String> = self.sessions.keys().cloned().collect();
                for session_id in queued {
                    self.return_queue_to_draft(&session_id, None, cx);
                }
                if let Some(active) = self.active.clone() {
                    let ch = {
                        let chat = self.ensure_session(&active);
                        chat.state.apply(AppMsg::Died { reason })
                    };
                    self.sync(&active, ch, cx);
                }
                // The engine died: the error banner shows it on screen;
                // this is for when the window is not looked at.
                self.notify(NotifyEvent::EngineDied, cx);
                false
            }
        }
    }

    /// Notifications from a live `session.event` (the "notifications and
    /// desktop icon" task): the turn's end and the automatic continues.
    /// Only this branch — opening a session from the sidebar folds its log
    /// through `on_events_response`, which never notifies — so past turns
    /// of an opened session say nothing. `started` is the session's turn
    /// start mark, read before the idle status clears it.
    pub(crate) fn note_live_event(
        &mut self,
        session: &str,
        env: &Value,
        started: Option<Instant>,
        cx: &mut Context<Self>,
    ) {
        if env.get("type").and_then(Value::as_str) == Some("turn/end") {
            let kind = env
                .get("data")
                .and_then(|data| data.get("reason"))
                .and_then(|reason| reason.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let title = self.session_title(session);
            let elapsed = started.map(|start| start.elapsed());
            // An unknown reason kind says nothing rather than guessing;
            // the user's stop (`aborted`/`interrupted`) decides to none.
            if let Some(event) = notify::turn_end_event(kind, title, elapsed) {
                self.notify(event, cx);
            }
        } else if let Some(event) = notify::auto_continue_event(env) {
            // An automatic continue: the decision is made, nothing is sent.
            self.notify(event, cx);
        }
    }

    /// The optional automatic review (2026-12-27): try to start it for
    /// `session_id`. Called from the live `session.changes` branch (after
    /// the card was added) and from `turn/end`, so it starts from whichever
    /// of the two arrives second — once per turn. Every condition of the
    /// task must hold; the first one that fails ends the try silently.
    pub(crate) fn maybe_start_auto_review(&mut self, session_id: &str, cx: &mut Context<Self>) {
        // The setting is on.
        if !self.settings.auto_review {
            return;
        }
        // The session and its kind: a session opened from the sidebar folds
        // its old log, so it never starts a review.
        let Some(chat) = self.sessions.get(session_id) else {
            return;
        };
        if chat.kind != SessionKind::Created {
            return;
        }
        // The changes card and its turn; both events must have arrived for
        // the same turn.
        let Some(card_index) = chat
            .state
            .items
            .iter()
            .rposition(|item| item.kind == ItemKind::FileChanges)
        else {
            return;
        };
        let Some(changes) = chat.state.items[card_index].changes.clone() else {
            return;
        };
        if changes.turn == 0 || changes.turn != chat.auto_review_end_turn {
            return;
        }
        // Once per turn.
        if chat.auto_review_done_turn == changes.turn {
            return;
        }
        // The last turn ended well.
        if !chat.auto_review_end_completed {
            return;
        }
        // At least one file whose name does not end in .md.
        if !changes
            .files
            .iter()
            .any(|file| !file.path.ends_with(".md"))
        {
            return;
        }
        // No texts waiting: none in the queue, none joining.
        if !chat.queue.is_empty() || !chat.joining.is_empty() {
            return;
        }
        // The nearest user item before the card does not start with the
        // review template's first line (the session is not itself a review).
        let prefix = super::review::review_request_prefix();
        if chat.state.items[..card_index]
            .iter()
            .rev()
            .find(|item| item.kind == ItemKind::User)
            .is_some_and(|item| item.text.starts_with(prefix))
        {
            return;
        }
        // All hold: mark the turn done and start the review.
        if let Some(chat) = self.sessions.get_mut(session_id) {
            chat.auto_review_done_turn = changes.turn;
        }
        self.start_auto_review(session_id, card_index, cx);
    }

    /// The decision, the send and the log (the "notifications GNOME
    /// keeps" task): [`notify::notify_event`] is the whole path — event +
    /// window active -> notification, send, and one line per event in
    /// serve.log (time, event kind, window active, sent or not,
    /// notify-send's exit code and stderr). An active state that cannot
    /// be read is `Unknown`: the window is treated as not active and the
    /// log says "unknown".
    pub(crate) fn notify(&mut self, event: NotifyEvent, cx: &mut Context<Self>) {
        // Settings task part 2: a kind the user turned off says nothing.
        if !settings::wants(&self.settings, &event) {
            return;
        }
        // Test builds: the lamp tests count the events that went out (the
        // send itself is a stub under `cfg(test)`).
        #[cfg(test)]
        crate::TEST_NOTIFY_KINDS
            .lock()
            .unwrap()
            .push(notify::event_kind(&event));
        let active = match cx.update_window(self.window_handle, |_, window, _| {
            window.is_window_active()
        }) {
            Ok(true) => notify::ActiveState::Active,
            Ok(false) => notify::ActiveState::Inactive,
            Err(_) => notify::ActiveState::Unknown,
        };
        notify::notify_event(&event, active);
    }

    /// Fold non-delta changes into the session's entities. The scroller and
    /// text states follow the session that is on screen: a background
    /// session's transcript updates its own state but never the visible
    /// list (piece 10 step 4b).
    pub(crate) fn sync(&mut self, session: &str, ch: Changes, cx: &mut Context<Self>) {
        let is_active = self.active.as_deref() == Some(session);
        if ch.appended > 0 {
            if let Some(chat) = self.sessions.get_mut(session) {
                // Create markdown states for new assistant-text rows before
                // the list renders them.
                let start = chat.state.items.len() - ch.appended;
                for idx in start..chat.state.items.len() {
                    match chat.state.items[idx].kind {
                        ItemKind::AssistantText if !chat.text_states.contains_key(&idx) => {
                            // ASK task: the markdown state sees only the text
                            // before an end-of-reply ASK block; item.text
                            // itself never changes.
                            let full = &chat.state.items[idx].text;
                            let text = match ask::split_ask(full) {
                                Some((before, _, _)) => before,
                                None => full.clone(),
                            };
                            let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
                            chat.text_states.insert(idx, ts);
                        }
                        // Start the card's click guard from the moment it
                        // appears (piece 10 step 3).
                        ItemKind::Approval => {
                            chat.approval_shown_at
                                .entry(idx)
                                .or_insert_with(Instant::now);
                        }
                        _ => {}
                    }
                }
            }
            if is_active {
                self.scroller.update(cx, |s, cx| s.append(ch.appended, cx));
            }
        }
        for idx in ch.finalized {
            if let Some(chat) = self.sessions.get_mut(session) {
                if let Some(ts) = chat.text_states.get(&idx).cloned() {
                    // ASK task: the finalized text loses an end-of-reply ASK
                    // block in the markdown state only (item.text stays).
                    let full = &chat.state.items[idx].text;
                    let text = match ask::split_ask(full) {
                        Some((before, _, _)) => before,
                        None => full.clone(),
                    };
                    ts.update(cx, |s, cx| s.set_text(&text, cx));
                }
            }
        }
        for idx in ch.cleared {
            if let Some(chat) = self.sessions.get_mut(session) {
                if let Some(ts) = chat.text_states.get(&idx).cloned() {
                    ts.update(cx, |s, cx| s.set_text("", cx));
                }
            }
        }
        // Two-agent turns: an agent step changed. Sync its inner
        // markdown states from the pending inner changes, re-measure
        // the step's row, and stay at the end while it grows — only
        // when the person was already at the end.
        if !ch.agent_steps_changed.is_empty() {
            let was_following = is_active
                && self
                    .scroller
                    .read_with(cx, |s, _| s.is_following_tail());
            for step_index in &ch.agent_steps_changed {
                self.sync_agent_pending(session, *step_index, cx);
            }
            if is_active {
                for step_index in &ch.agent_steps_changed {
                    self.scroller.update(cx, |s, cx| {
                        s.remeasure_items(*step_index..*step_index + 1, cx);
                    });
                }
                if was_following {
                    self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
                }
            }
        }
        if is_active && ch.approval_shown {
            // The new card sits at the end of the list: follow it even when
            // the user had scrolled up to read older messages.
            self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        }
        // Piece 11: a file-changes card landed at the end of the turn;
        // follow the end so the card is on screen. No attention request:
        // the card needs no answer.
        if is_active && ch.changes_shown {
            self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        }
        // tools_changed / status / error: the notify below redraws them.
        self.refresh_row(session);
        // The 2026-12-26 task: an event can move the needle's target (a
        // step end sets the last finished step's rate, a turn end clears
        // it). Only the session on screen draws the needle.
        if is_active {
            self.refresh_needle(cx);
        }
        cx.notify();
    }

    /// Fold a delta's changes: append new rows, push streamed text, and
    /// re-measure the rows whose height just grew (the GPUI list does not
    /// re-measure changed heights on its own).
    pub(crate) fn sync_delta(
        &mut self,
        session: &str,
        ch: Changes,
        effect: DeltaEffect,
        cx: &mut Context<Self>,
    ) {
        let is_active = self.active.as_deref() == Some(session);
        if ch.appended > 0 {
            if let Some(chat) = self.sessions.get_mut(session) {
                let start = chat.state.items.len() - ch.appended;
                for idx in start..chat.state.items.len() {
                    match chat.state.items[idx].kind {
                        ItemKind::AssistantText if !chat.text_states.contains_key(&idx) => {
                            let text = chat.state.items[idx].text.clone();
                            let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
                            chat.text_states.insert(idx, ts);
                        }
                        ItemKind::Approval => {
                            chat.approval_shown_at
                                .entry(idx)
                                .or_insert_with(Instant::now);
                        }
                        _ => {}
                    }
                }
            }
            if is_active {
                self.scroller.update(cx, |s, cx| s.append(ch.appended, cx));
            }
        }
        let mut remeasure: Vec<usize> = Vec::new();
        match effect {
            DeltaEffect::Text {
                index,
                text,
                created,
            } => {
                if !created {
                    // The state was created with the first delta's text
                    // already in it; later deltas push.
                    if let Some(chat) = self.sessions.get_mut(session) {
                        if let Some(ts) = chat.text_states.get(&index).cloned() {
                            let text = text.clone();
                            ts.update(cx, |s, cx| s.push_str(&text, cx));
                        }
                    }
                }
                remeasure.push(index);
            }
            DeltaEffect::Reasoning { index } => remeasure.push(index),
            DeltaEffect::Reset { indices } => {
                if let Some(chat) = self.sessions.get_mut(session) {
                    for idx in &indices {
                        if let Some(ts) = chat.text_states.get(idx).cloned() {
                            ts.update(cx, |s, cx| s.set_text("", cx));
                        }
                    }
                }
                remeasure.extend(indices);
            }
            DeltaEffect::Ignored => {}
        }
        // Only the visible transcript needs re-measuring (piece 10 step
        // 4b): a background session's rows grow in their own state.
        if is_active {
            for idx in remeasure {
                self.scroller.update(cx, |s, cx| {
                    s.remeasure_items(idx..idx + 1, cx);
                });
            }
            // The 2026-12-26 task: the delta moves the live rate — the
            // needle's target — so refresh it; the loop starts when a turn
            // starts, when the target changes or with the sweep.
            self.refresh_needle(cx);
        }
        self.refresh_row(session);
        cx.notify();
    }

    /// Sync one agent step's pending inner changes (from a
    /// `pair/event`): create inner markdown states for appended
    /// assistant-text rows, set a finished text once, empty a
    /// cleared one.
    fn sync_agent_pending(&mut self, session: &str, step_index: usize, cx: &mut Context<Self>) {
        let Some(data) = self.sessions.get_mut(session).and_then(|chat| {
            let agent_step = chat.state.agent_step_mut(step_index)?;
            let inner_ch = std::mem::take(&mut agent_step.pending_inner);
            let appended_texts: Vec<(usize, String)> = if inner_ch.appended > 0 {
                let start = agent_step.inner.items.len() - inner_ch.appended;
                (start..agent_step.inner.items.len())
                    .filter(|&idx| agent_step.inner.items[idx].kind == ItemKind::AssistantText)
                    .map(|idx| (idx, agent_step.inner.items[idx].text.clone()))
                    .collect()
            } else {
                Vec::new()
            };
            let finalized: Vec<(usize, String)> = inner_ch
                .finalized
                .iter()
                .filter_map(|&idx| {
                    agent_step
                        .inner
                        .items
                        .get(idx)
                        .map(|item| (idx, item.text.clone()))
                })
                .collect();
            Some((inner_ch, appended_texts, finalized))
        }) else {
            return;
        };
        let (inner_ch, appended_texts, finalized) = data;
        if let Some(chat) = self.sessions.get_mut(session) {
            for (inner, text) in appended_texts {
                if !chat.agent_text_states.contains_key(&(step_index, inner)) {
                    let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
                    chat.agent_text_states.insert((step_index, inner), ts);
                }
            }
            for (inner, text) in finalized {
                if let Some(ts) = chat
                    .agent_text_states
                    .get(&(step_index, inner))
                    .cloned()
                {
                    ts.update(cx, |s, cx| s.set_text(&text, cx));
                }
            }
            for inner in inner_ch.cleared {
                if let Some(ts) = chat
                    .agent_text_states
                    .get(&(step_index, inner))
                    .cloned()
                {
                    ts.update(cx, |s, cx| s.set_text("", cx));
                }
            }
        }
    }

    /// Fold one agent delta: update only that step's inner text
    /// state and re-measure only that step's row. Never the full
    /// `sync` for each delta.
    pub(crate) fn sync_agent_delta(
        &mut self,
        session: &str,
        step_index: usize,
        ch: Changes,
        effect: DeltaEffect,
        cx: &mut Context<Self>,
    ) {
        let is_active = self.active.as_deref() == Some(session);
        if ch.appended > 0 && is_active {
            // A plan step was appended to the main list.
            self.scroller.update(cx, |s, cx| s.append(ch.appended, cx));
        }
        match effect {
            DeltaEffect::Text {
                index,
                text,
                created,
            } => {
                if created {
                    if let Some(chat) = self.sessions.get_mut(session) {
                        let inner_text = chat
                            .state
                            .agent_step(step_index)
                            .and_then(|step| step.inner.items.get(index))
                            .map(|item| item.text.clone());
                        if let Some(inner_text) = inner_text {
                            if !chat.agent_text_states.contains_key(&(step_index, index)) {
                                let ts = cx.new(|cx| TextViewState::markdown(&inner_text, cx));
                                chat.agent_text_states.insert((step_index, index), ts);
                            }
                        }
                    }
                } else if let Some(chat) = self.sessions.get_mut(session) {
                    if let Some(ts) = chat
                        .agent_text_states
                        .get(&(step_index, index))
                        .cloned()
                    {
                        let text = text.clone();
                        ts.update(cx, |s, cx| s.push_str(&text, cx));
                    }
                }
            }
            DeltaEffect::Reset { indices } => {
                if let Some(chat) = self.sessions.get_mut(session) {
                    for inner in indices {
                        if let Some(ts) = chat
                            .agent_text_states
                            .get(&(step_index, inner))
                            .cloned()
                        {
                            ts.update(cx, |s, cx| s.set_text("", cx));
                        }
                    }
                }
            }
            DeltaEffect::Reasoning { .. } | DeltaEffect::Ignored => {}
        }
        if is_active && !ch.agent_steps_changed.is_empty() {
            let was_following = self
                .scroller
                .read_with(cx, |s, _| s.is_following_tail());
            for step in &ch.agent_steps_changed {
                self.scroller.update(cx, |s, cx| {
                    s.remeasure_items(*step..*step + 1, cx);
                });
            }
            if was_following {
                self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
            }
            self.refresh_needle(cx);
        }
        self.refresh_row(session);
        cx.notify();
    }

}

/// The 2026-12-26 task: the text of a `user/message` event's content — the
/// text blocks joined with newlines, the shape `state.rs`'s `join_content`
/// gives the state. A join's row matches the event only when the texts are
/// equal.
fn join_event_text(content: Option<&Value>) -> String {
    let Some(Value::Array(blocks)) = content else {
        return String::new();
    };
    let mut out = String::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(t) = block.get("text").and_then(Value::as_str) {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(t);
            }
        }
    }
    out
}
