use super::*;

impl ChatView {

    /// The answer to a `files/list` for the `@` popup. A late answer for an
    /// older query — the popup has moved on, closed, or switched to the command
    /// list — is dropped; otherwise the candidates become rows: the file name in
    /// ink, the folder muted, the matched letters marked for cyan.
    pub(crate) fn on_file_list_response(
        &mut self,
        query: String,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        // Drop a stale answer: the popup no longer shows this query.
        if self.popup.kind != Some(popup::PopupKind::Files) || self.popup.query != query {
            return;
        }
        // An error or a missing result leaves the current rows in place — the
        // old index keeps answering until a newer query supersedes it.
        let Some(result) = result.filter(|_| error.is_none()) else {
            return;
        };
        let Some(candidates) = result.get("candidates").and_then(Value::as_array) else {
            return;
        };
        let items = candidates
            .iter()
            .filter_map(|c| {
                let path = c.get("path").and_then(Value::as_str)?;
                let is_dir = c.get("kind").and_then(Value::as_str) == Some("directory");
                // Sessions task STEP 1: a folder row shows its name with a
                // trailing "/" and, on the right, its parent folder; a file
                // row keeps its name and folder. No row reads as a file with
                // its own full path beside it.
                let (label, detail) =
                    crate::mentions::row_label_and_detail(path, is_dir);
                Some(popup::PopupItem {
                    detail,
                    candidate: Some(crate::mentions::FileCandidate {
                        path: path.to_string(),
                        is_dir,
                    }),
                    matched: crate::mentions::matched_ranges(&label, &query),
                    label,
                    command: None,
                })
            })
            .collect();
        self.popup.set_items(items);
        cx.notify();
    }

    /// The answer to `session/compact`: one muted line in the transcript and
    /// the context figure follows the compacted size.
    pub(crate) fn on_compact_response(
        &mut self,
        session: &str,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.sessions.get_mut(session) else {
            return;
        };
        chat.running = false;
        chat.started = None;
        let (notice, after) = match (result, error) {
            (Some(result), None) => {
                let outcome = result.get("outcome").and_then(Value::as_str).unwrap_or("");
                let after = if outcome == "done" {
                    result.get("tokensAfter").and_then(Value::as_u64)
                } else {
                    None
                };
                let notice = match outcome {
                    "done" => {
                        let before = result
                            .get("tokensBefore")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        // STEP 3: figures without a priced basis are the byte
                        // fallback's estimate — the notice says "about".
                        let about = if result.get("estimated") == Some(&json!(true)) {
                            "about "
                        } else {
                            ""
                        };
                        format!(
                            "Compacted: {about}{} → {} tokens",
                            format_count(before),
                            format_count(after.unwrap_or(0))
                        )
                    }
                    "nothing" => "Nothing to compact yet".to_string(),
                    "failed" => {
                        let reason = result
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown");
                        format!("Compact failed: {reason}")
                    }
                    _ => "Compact failed: the engine returned no outcome".to_string(),
                };
                (notice, after)
            }
            (None, Some(error)) => (format!("Compact failed: {error}"), None),
            _ => ("Compact failed: no answer from the engine".to_string(), None),
        };
        if let Some(after) = after {
            chat.state.context_tokens = Some(after);
        }
        let ch = chat.state.push_notice(notice);
        self.sync(session, ch, cx);
    }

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

    /// A prompt's response (piece 10 step 4b).
    pub(crate) fn on_prompt_response(
        &mut self,
        session: &str,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let failed = error.is_some();
        let ch = {
            let Some(chat) = self.sessions.get_mut(session) else {
                return;
            };
            chat.prompt_id = None;
            match error {
                Some(e) => {
                    chat.running = false;
                    chat.started = None;
                    chat.state.apply(AppMsg::PromptAck(Err(e)))
                }
                None => chat.state.apply(AppMsg::PromptAck(Ok(result.unwrap_or_default()))),
            }
        };
        if failed && !self.active_running() {
            // A failed prompt ends the visible turn: the footer tick stops
            // (piece 10 step 3). A background session's failure never stops
            // the visible turn's tick.
            self.stop_tick();
            self.stop_pulse_loop();
        }
        // Piece 10 step 7 rule 5: a failed prompt returns the queue to the
        // composer — the turn never started, so the queued text is the
        // user's to keep.
        if failed {
            self.return_queue_to_draft(session, None, cx);
        }
        self.sync(session, ch, cx);
    }

    /// The 2026-12-26 task: the "Send now" join's answer. `accepted:
    /// true` — the running turn took the text; the joining row stays until
    /// the matching `user/message` event draws the bubble. `accepted:
    /// false`, an error or no answer: the text goes to the front of the
    /// queue; if the session is idle by then, it is sent as a normal
    /// prompt.
    pub(crate) fn on_steer_response(
        &mut self,
        session: &str,
        text: &str,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let accepted = error.is_none()
            && result
                .as_ref()
                .and_then(|result| result.get("accepted"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
        if accepted {
            // The turn took the text; the row waits for its event.
            return;
        }
        if self
            .sessions
            .get(session)
            .is_some_and(|chat| !chat.running)
        {
            // Idle by now: the text goes out as a normal prompt, exactly
            // once — it left the queue for the join, so nothing sends it
            // again.
            self.dispatch_queued(session, text, cx);
        } else {
            if let Some(chat) = self.sessions.get_mut(session) {
                chat.queue.insert(0, text.to_string());
            }
            cx.notify();
        }
    }

    /// The resume of a `Loaded` session answered (piece 10 step 4b). On OK
    /// the carried text goes out now — a prompt, or a `/compact` command (the
    /// reopened-session compact); on error the turn never starts: the draft
    /// stays exactly as typed and a muted line explains why.
    ///
    /// Waking a session must not erase what the user typed. The carried text
    /// came from the text box only when `from_text_box` (a prompt, a typed
    /// `/compact`): on OK that session's draft empties, and the textarea
    /// cleans and focuses only when the session is the active one — the box
    /// is shared, so another session's text in it survives. The CONTEXT
    /// detail's button (`from_text_box` false) wrote neither: the OK branch
    /// touches neither the box nor the draft.
    pub(crate) fn on_resume_response(
        &mut self,
        session: &str,
        text: String,
        from_text_box: bool,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(error) = error else {
            if let Some(chat) = self.sessions.get_mut(session) {
                chat.resumed = true;
                chat.notice = None;
            }
            if from_text_box {
                // The prompt goes out now: the input cleans with it — but
                // only when the session is on screen; the box may carry
                // another session's text meanwhile.
                if self.active.as_deref() == Some(session) {
                    let textarea = self.textarea.clone();
                    let window_handle = self.window_handle;
                    let _ = cx.update_window(window_handle, |_, window, cx| {
                        textarea.update(cx, |s, cx| {
                            s.clean(window, cx);
                            s.focus(window, cx);
                        });
                    });
                    // Attachments task (Juan 2026-12-25): what cleans the
                    // box clears the attachments; an ask_draft restored
                    // below puts its own back.
                    self.attachments.clear();
                }
                if let Some(chat) = self.sessions.get_mut(session) {
                    chat.draft = String::new();
                }
            }
            // ASK-resume bug fix: the draft an `answer_ask` stored for this
            // session goes back — to the text box when the session is on
            // screen, to that chat's draft otherwise.
            if self.ask_draft.as_ref().is_some_and(|(id, _)| id == session) {
                if let Some((_, draft)) = self.ask_draft.take() {
                    if self.active.as_deref() == Some(session) {
                        // Attachments task: the stored draft splits — the
                        // text goes to the box, the attachments to the
                        // view.
                        let (text, attachments) = attachments::split(&draft);
                        self.attachments = attachments;
                        let textarea = self.textarea.clone();
                        let window_handle = self.window_handle;
                        let _ = cx.update_window(window_handle, |_, window, cx| {
                            textarea.update(cx, |s, cx| {
                                s.set_value(&text, window, cx);
                            });
                        });
                    } else if let Some(chat) = self.sessions.get_mut(session) {
                        chat.draft = draft;
                    }
                }
            }
            // Piece 10 step 7: the carried text goes out through the shared
            // dispatch. A loaded session never carries a folder (it runs
            // where its log says), and the prompt carries the session's
            // effort (piece 10 step 6). The dispatch recognises a carried
            // `/compact` (the reopened-session compact, STEP 1) and sends it
            // as a compaction, not as a prompt.
            self.dispatch_queued(session, &text, cx);
            self.refresh_row(session);
            return;
        };
        // ASK-resume bug fix: a failed resume drops the stored draft.
        if self.ask_draft.as_ref().is_some_and(|(id, _)| id == session) {
            self.ask_draft = None;
        }
        // Resume failed: the draft stays in the textarea and the session
        // stays idle, so the user can fix and retry (piece 10 step 4b).
        if let Some(chat) = self.sessions.get_mut(session) {
            chat.running = false;
            chat.started = None;
            chat.notice = Some(format!("Could not resume the session: {error}"));
        }
        if !self.active_running() {
            self.stop_tick();
            self.stop_pulse_loop();
        }
        self.refresh_row(session);
        cx.notify();
    }

    /// The log of a `Loaded` session arrived (piece 10 step 4b): fold its
    /// events into the state, build the transcript's markdown states, and —
    /// when the session is on screen — rebuild the list and sit at the
    /// bottom.
    pub(crate) fn on_events_response(
        &mut self,
        session: &str,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.sessions.get_mut(session) else {
            return;
        };
        chat.loaded = true;
        match error {
            Some(e) => {
                chat.notice = Some(format!("Could not open the session log: {e}"));
            }
            None => {
                // "Go back" task: a copy's owed notice shows with its opened
                // log; every other session's notice clears as before.
                chat.notice = chat.open_notice.take();
                let events = result
                    .as_ref()
                    .and_then(|r| r.get("events"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                // Piece 10 step 6: the session's effort is the last
                // `request/header` the log recorded; a log without one
                // keeps the inherited effort.
                let mut logged_effort = None;
                for env in &events {
                    if env.get("type").and_then(Value::as_str) != Some("request/header") {
                        continue;
                    }
                    if let Some(effort) = env
                        .get("data")
                        .and_then(|data| data.get("header"))
                        .and_then(|header| header.get("config"))
                        .and_then(|config| config.get("reasoningEffort"))
                        .and_then(Value::as_str)
                    {
                        logged_effort = Some(effort.to_string());
                    }
                }
                 if let Some(effort) = logged_effort {
                     chat.effort = effort;
                 }
                 // Piece 11: fold the log, marking where each turn ended so
                 // the saved change reports can be interleaved after the turn
                 // they belong to.
                 let mut turn_ends: Vec<(u64, usize)> = Vec::new();
                 for env in &events {
                     chat.state.apply(AppMsg::Event(env.clone()));
                     if env.get("type").and_then(Value::as_str) == Some("turn/end") {
                         if let Some(turn) = env
                             .get("data")
                             .and_then(|data| data.get("turn"))
                             .and_then(Value::as_u64)
                         {
                             turn_ends.push((turn, chat.state.items.len()));
                         }
                     }
                 }
                 // Piece 11: the saved reports beside the log. Each lands at
                 // the end of its turn; a report whose turn never closed (a
                 // turn the log has no `turn/end` for) goes to the end of the
                 // transcript. A report that parses to no files shows nothing.
                 let reports: Vec<Value> = result
                     .as_ref()
                     .and_then(|r| r.get("changes"))
                     .and_then(Value::as_array)
                     .cloned()
                     .unwrap_or_default();
                 for report in reports {
                     let Some(changes) = parse_turn_changes(&report) else {
                         continue;
                     };
                     let idx = turn_ends
                         .iter()
                         .rev()
                         .find(|(turn, _)| *turn == changes.turn)
                         .map(|(_, idx)| *idx)
                         .unwrap_or(chat.state.items.len());
                     chat.state.items.insert(
                         idx,
                         Item {
                             kind: ItemKind::FileChanges,
                             text: String::new(),
                             tool: None,
                             open: false,
                             approval: None,
                             changes: Some(changes),
                             time: None,
                         },
                     );
                 }
             }
         }
        // The transcript's markdown states and approval guards follow the
        // folded items.
        let count = chat.state.items.len();
        for idx in 0..count {
            match chat.state.items[idx].kind {
                ItemKind::AssistantText if !chat.text_states.contains_key(&idx) => {
                    // ASK task: the markdown state sees only the text before
                    // an end-of-reply ASK block; item.text itself never
                    // changes.
                    let full = &chat.state.items[idx].text;
                    let text = match ask::split_ask(full) {
                        Some((before, _, _)) => before,
                        None => full.clone(),
                    };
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
        let is_active = self.active.as_deref() == Some(session);
        if is_active {
            self.scroller.update(cx, |s, cx| {
                s.reset(count, cx);
                s.scroll_to_end(cx);
            });
        }
        cx.notify();
    }

    /// "Go back" task: the `session/fork` answer. On error the source
    /// chat's notice says why. On OK the answer's new session id gets a
    /// `Loaded` chat built like the one `open_session` makes — but with
    /// the source's folder and effort, because the new session is not in
    /// the sidebar rows yet — carrying the message's text as its draft
    /// and the copy's notice as its `open_notice` (the events answer
    /// moves it to `notice`). Opening it folds the copy's log; the list
    /// refresh brings its sidebar row.
    pub(crate) fn on_fork_response(
        &mut self,
        source: &str,
        text: String,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(error) = error {
            if let Some(chat) = self.sessions.get_mut(source) {
                chat.notice = Some(format!("Could not go back: {error}"));
            }
            cx.notify();
            return;
        }
        let Some(new_id) = result
            .and_then(|r| r.get("sessionId").and_then(Value::as_str).map(str::to_string))
        else {
            return;
        };
        let (folder, effort) = self
            .sessions
            .get(source)
            .map(|chat| (chat.folder.clone(), chat.effort.clone()))
            .unwrap_or((None, self.default_effort.clone()));
        let cwd = folder.clone().unwrap_or_else(|| self.cwd.clone());
        let mut chat = SessionChat::new(
            ChatState::new(cwd),
            SessionKind::Loaded,
            folder,
            effort,
        );
        // The message's text waits in the copy's text box — not sent — and
        // the copy owes the user one muted line about what the copy is.
        chat.draft = text;
        chat.open_notice = Some(
            "Copy of the session up to here. Files changed after this message were not restored."
                .to_string(),
        );
        self.sessions.insert(new_id.clone(), chat);
        self.open_session(&new_id, cx);
        self.request_list(None);
        cx.notify();
    }

    /// The session list arrived (piece 10 step 4b): replace the rows, then
    /// re-apply the live dots from the sessions this view knows about.
    pub(crate) fn on_list_response(
        &mut self,
        result: Option<Value>,
        cx: &mut Context<Self>,
        for_session: Option<&str>,
    ) {
        let items = result
            .as_ref()
            .and_then(|r| r.get("items"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let Some(id) = item.get("sessionId").and_then(Value::as_str) else {
                continue;
            };
            // Sidebar task step 2: the row's text is the engine's `label`
            // (what the session did). The `title` stays on the wire as a
            // fallback for an older server that does not send `label`.
            let label = item
                .get("label")
                .and_then(Value::as_str)
                .or_else(|| item.get("title").and_then(Value::as_str))
                .unwrap_or("untitled");
            let cwd = item.get("cwd").and_then(Value::as_str).unwrap_or("");
            let updated = item
                .get("updatedAt")
                .and_then(Value::as_u64)
                .or_else(|| item.get("createdAt").and_then(Value::as_u64))
                .unwrap_or(0);
            let last_end = item
                .get("lastEnd")
                .and_then(Value::as_str)
                .unwrap_or("open")
                .to_string();
            let worked_ms = item.get("workedMs").and_then(Value::as_u64).unwrap_or(0);
            let turns = item.get("turns").and_then(Value::as_u64).unwrap_or(0);
            let files_changed = item.get("filesChanged").and_then(Value::as_u64);
            let added = item.get("added").and_then(Value::as_u64);
            let removed = item.get("removed").and_then(Value::as_u64);
            // Sessions task STEP 3: the engine's archive flag. The label
            // already carries the custom title (the engine's own rule), so
            // the row only needs to know whether it is archived.
            let archived = item.get("archived").and_then(Value::as_bool).unwrap_or(false);
            rows.push(SessionRow {
                id: id.to_string(),
                label: label.to_string(),
                cwd: cwd.to_string(),
                updated,
                running: false,
                waiting_approval: false,
                last_end,
                worked_ms,
                turns,
                files_changed,
                added,
                removed,
                archived,
            });
        }
        // Live dots: the sessions this view already knows (piece 10 step
        // 4b) carry their own status and approval state.
        for row in &mut rows {
            if let Some(chat) = self.sessions.get(&row.id) {
                row.running = chat.running;
                row.waiting_approval = chat.state.waiting_for_approval();
            }
        }
        self.rows = rows;
        // Dock-polish task STEP 2: the turn refresh's answer must hold the
        // running session. When it does not — an older server, a log the
        // reader cannot summarise yet — the session is marked missing and
        // the next `step/start` asks again, at most `MAX_TURN_LIST_ASKS`
        // times per turn.
        if let Some(session) = for_session {
            if !self.rows.iter().any(|row| row.id == session) {
                if let Some(chat) = self.sessions.get_mut(session) {
                    chat.turn_list_missing = true;
                }
            }
        }
        // Dock-polish task STEP 3: a row that left the list takes its
        // tooltip card and hover state with it.
        if let Some(tooltip) = self.row_tooltip.clone() {
            if !self.rows.iter().any(|row| row.id == tooltip.id) {
                self.row_tooltip = None;
                self.row_hover = None;
            }
        }
        // STEP 2 of the status strip task: the top-level `taskMinutes` — the
        // time-estimate sample. An older server that does not send it leaves
        // the sample as it was (empty until one answers).
        if let Some(minutes) = result
            .as_ref()
            .and_then(|r| r.get("taskMinutes"))
            .and_then(Value::as_array)
        {
            self.task_minutes = minutes.iter().filter_map(Value::as_f64).collect();
        }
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
