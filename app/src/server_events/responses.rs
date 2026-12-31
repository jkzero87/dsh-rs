//! ChatView's answers from the engine: the handlers of the files, compact, prompt, steer, resume, events, fork and list responses.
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
