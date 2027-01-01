use super::*;

impl ChatView {

    pub(crate) fn send(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Attachments task (Juan 2026-12-25): the text arrives in the
        // stored form — the box's text with the attachments' markers —
        // from [`ChatView::composer_stored`]; a message with attachments
        // and no text carries the markers alone and sends.
        let text = text.trim().to_string();
        if text.is_empty() || !self.initialized {
            return;
        }
        let Some(session_id) = self.active.clone() else {
            return;
        };
        // The `/compact` command and the unknown-command guard run before the
        // repo warning: a compaction is not a task, and an unknown command is
        // never sent. The local commands (`/new`, `/stop`, `/folder`,
        // `/effort`, `/help`) run here too — before the queue check — so they
        // work while a turn runs and never enter the queue.
        // The stored form's text part is what the commands see: a command
        // with attachments in the box still runs as the command, and the
        // markers never leak into a command's argument or its notice.
        let body = attachments::split(&text).0;
        match classify_send(&body) {
            SendKind::UnknownCommand => {
                self.reject_unknown_command(&session_id, &body, cx);
                return;
            }
            SendKind::Compact(instructions) => {
                self.send_compact(&session_id, instructions, false, window, cx);
                return;
            }
            SendKind::New => {
                self.clear_composer(window, cx);
                self.new_session(cx);
                return;
            }
            SendKind::Stop => {
                self.clear_composer(window, cx);
                self.stop(window, cx);
                return;
            }
            SendKind::Folder => {
                self.run_folder_command(&session_id, window, cx);
                return;
            }
            SendKind::Effort(level) => {
                self.run_effort_command(&level, &session_id, window, cx);
                return;
            }
            SendKind::Help => {
                self.run_help_command(&session_id, window, cx);
                return;
            }
            // Sessions task STEP 3: the session on screen's own commands.
            // `/rename` alone opens the row's label as the rename field;
            // `/rename <name>` sends the title right away. `/export` writes
            // the session's Markdown to the download folder. Both work while
            // a turn runs and never enter the queue.
            SendKind::Rename(name) => {
                self.clear_composer(window, cx);
                if name.trim().is_empty() {
                    self.begin_rename(&session_id, window, cx);
                } else {
                    self.apply_session_title(&session_id, name.trim());
                }
                return;
            }
            SendKind::Export => {
                self.clear_composer(window, cx);
                let label = self
                    .rows
                    .iter()
                    .find(|row| row.id == session_id)
                    .map(|row| row.label.clone())
                    .unwrap_or_default();
                self.export_row(&session_id, &label, cx);
                return;
            }
            SendKind::Message => {}
        }
        // The 2026-12-21 audit: a task naming another repo folder is not
        // sent by the first Send. The warning waits for the same text again;
        // editing the text clears it (the textarea's Change listener).
        if let Some(chat) = self.sessions.get_mut(&session_id) {
            let warning = chat
                .folder
                .as_deref()
                .and_then(|folder| repo_warning(&text, folder));
            match warning {
                Some(warning) if chat.repo_warning.as_deref() == Some(warning.as_str()) => {
                    // The second Send with the same text: it goes through.
                    chat.repo_warning = None;
                }
                Some(warning) => {
                    chat.repo_warning = Some(warning);
                    cx.notify();
                    return;
                }
                None => chat.repo_warning = None,
            }
        }
        // Piece 10 step 7 rule 1: typing while the session runs queues the
        // text — it waits in the queue card until an idle sends it. The
        // exception: while a resume of this session is in flight the text is
        // still in the textarea (the resume carries it), so Enter does
        // nothing.
        if self
            .sessions
            .get(&session_id)
            .is_some_and(|chat| chat.running)
        {
            let resume_in_flight = self.pending_requests.values().any(|pending| {
                matches!(pending, PendingRequest::Resume { session, .. } if session == &session_id)
            });
            if !resume_in_flight {
                if let Some(chat) = self.sessions.get_mut(&session_id) {
                    chat.queue.push(text.clone());
                }
                // The input cleans with the queue: the text now waits above
                // the composer, not in it. The attachments go with the text
                // — the queue holds the stored form — and the view's clear
                // with the box.
                self.textarea.update(cx, |s, cx| {
                    s.clean(window, cx);
                    s.focus(window, cx);
                });
                self.attachments.clear();
                if let Some(chat) = self.sessions.get_mut(&session_id) {
                    chat.draft = String::new();
                }
                cx.notify();
            }
            return;
        }
        // The agents change (Juan 2026-12-29): while the switch mounts the
        // engines no prompt goes out — the text stays in the box and a
        // short notice says the model is moving.
        if action_under_way(&self.model_action) {
            if let Some(chat) = self.sessions.get_mut(&session_id) {
                chat.notice = Some("The model is changing".to_string());
            }
            cx.notify();
            return;
        }
        let needs_resume = self
            .sessions
            .get(&session_id)
            .is_some_and(|chat| chat.kind == SessionKind::Loaded && !chat.resumed);
        if needs_resume {
            // A session opened from the sidebar resumes before its first
            // prompt (piece 10 step 4b). The draft stays in the textarea
            // until the resume answers OK, so a failed resume keeps it
            // exactly as typed; `running` blocks a second Enter while the
            // resume is in flight.
            if let Some(chat) = self.sessions.get_mut(&session_id) {
                chat.draft = text.clone();
                chat.running = true;
                if chat.started.is_none() {
                    chat.started = Some(Instant::now());
                }
                chat.notice = None;
            }
            if let Some(client) = &self.client {
                let request_id =
                    client.request("session/resume", json!({ "sessionId": session_id }));
                self.pending_requests.insert(
                    request_id,
                    PendingRequest::Resume {
                        session: session_id.clone(),
                        text: text.clone(),
                        // A prompt's text came from the text box: the resume
                        // OK may clean the box and empty the draft with it.
                        from_text_box: true,
                    },
                );
            } else {
                // No wire (layout tests): nothing can resume; leave the
                // session idle so Send stays usable.
                if let Some(chat) = self.sessions.get_mut(&session_id) {
                    chat.running = false;
                }
            }
            self.ensure_tick(cx);
            self.refresh_needle(cx);
        } else {
            // The prompt goes out now: the input cleans with it.
            self.textarea.update(cx, |s, cx| {
                s.clean(window, cx);
                s.focus(window, cx);
            });
            if let Some(chat) = self.sessions.get_mut(&session_id) {
                chat.draft = String::new();
            }
            self.dispatch_prompt(&session_id, &text, cx);
            // Attachments task: the prompt went out with its markers; what
            // cleaned the text box clears the attachments too.
            self.attachments.clear();
            cx.notify();
        }
        cx.notify();
    }

    /// ASK task (Juan 2026-12-23): an answer button sends its option as a
    /// normal message of the session on screen, through `send`. A draft in
    /// the text box is put back afterwards — the button never eats it. It
    /// does nothing while a turn runs.
    pub(crate) fn answer_ask(
        &mut self,
        option: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session_id) = self.active.clone() else {
            return;
        };
        if self
            .sessions
            .get(&session_id)
            .is_some_and(|chat| chat.running)
        {
            return;
        }
        // Attachments task (Juan 2026-12-25): the draft the answer restores
        // is the box's text with the attachments' markers — the stored form
        // — so an empty box with attachments still carries them.
        let draft = self.composer_stored(cx);
        // ASK-resume bug fix: a session that needs a resume carries the
        // answer until the resume answers OK, and the OK branch cleans the
        // text box — so a non-empty draft waits in `ask_draft` and
        // `on_resume_response` puts it back. The normal path restores the
        // draft right here, as before.
        let needs_resume = self
            .sessions
            .get(&session_id)
            .is_some_and(|chat| chat.kind == SessionKind::Loaded && !chat.resumed);
        if !draft.is_empty() && needs_resume {
            self.ask_draft = Some((session_id.clone(), draft.clone()));
        }
        self.send(option, window, cx);
        if !draft.is_empty() && !needs_resume {
            self.set_composer_stored(&draft, window, cx);
        }
        cx.notify();
    }

    /// Close-cut task (Juan 2026-12-31): the "Continue" button under the
    /// "Rustia was closed during this task." line sends the continue
    /// message the same way the text box does — through `send` — and the
    /// button goes away with the cut mark. It does nothing while a turn
    /// runs.
    pub(crate) fn continue_cut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_running() {
            return;
        }
        if let Some(chat) = self.active_chat_mut() {
            chat.state.cut_notice = None;
        }
        self.send("Continue the task from where it stopped.", window, cx);
    }

    /// "Go back" task (Juan 2026-12-23): a user message's "Go back" opens a
    /// copy of the session that ends just before it, with the message's
    /// text back in the text box, not sent. Nothing happens when there is
    /// no session on screen, its turn runs, or the item is not a user
    /// bubble. Turn 1 needs no engine round trip — a fresh session is the
    /// copy. Turn 2 and up: `session/fork` with the turn; the answer builds
    /// the copy (server_events.rs).
    pub(crate) fn go_back(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(session_id) = self.active.clone() else {
            return;
        };
        let (turn, text, folder, effort) = {
            let Some(chat) = self.sessions.get(&session_id) else {
                return;
            };
            if chat.state.turn_running() {
                return;
            }
            let Some(turn) = chat.state.turn_of_item(index) else {
                return;
            };
            let Some(item) = chat.state.items.get(index) else {
                return;
            };
            (
                turn,
                item.text.clone(),
                chat.folder.clone(),
                chat.effort.clone(),
            )
        };
        if turn >= 2 {
            // Turn 2 and up: the engine forks the session at the turn —
            // the copy ends just before the message. The answer opens the
            // copy with the text in its text box.
            if let Some(client) = &self.client {
                let request_id = client.request(
                    "session/fork",
                    json!({ "sessionId": session_id, "turn": turn }),
                );
                self.pending_requests.insert(
                    request_id,
                    PendingRequest::Fork {
                        source: session_id,
                        text,
                    },
                );
            }
        } else {
            // Turn 1: the copy is a fresh session — like the review button
            // (`start_review`), one `create_session` call gives it the
            // source's folder and effort and the message's text as its
            // draft, so `activate` puts the text in the text box and no
            // empty draft erases it. Not sent.
            self.create_session(new_session_id(), folder, effort, text, cx);
        }
        cx.notify();
    }

    /// Send one prompt out (piece 10 step 7): the part of `send` that puts
    /// a message on the wire. No window, no textarea, no draft — it serves
    /// the first send, the resume's OK branch and the queue alike. The
    /// session goes running even with no wire (layout tests). The folder
    /// rule and the effort stay as they were (piece 10 step 6): the folder
    /// rides the created session's first prompt, the effort rides every
    /// prompt.
    pub(crate) fn dispatch_prompt(&mut self, session_id: &str, text: &str, cx: &mut Context<Self>) {
        let (prompt_cwd, prompt_effort, prompt_agents) = {
            let Some(chat) = self.sessions.get(session_id) else {
                return;
            };
            let prompt_cwd = match chat.kind {
                SessionKind::Created if !chat.prompted => chat.folder.clone(),
                _ => None,
            };
            // The two-agent switch: the window's number rides the prompt —
            // a prompt on 2 carries `"agents": 2`; a prompt on 1 is the one
            // of today.
            let prompt_agents = if self.agents == 2 { Some(2) } else { None };
            (prompt_cwd, Some(chat.effort.clone()), prompt_agents)
        };
        if let Some(chat) = self.sessions.get_mut(session_id) {
            chat.running = true;
            if chat.started.is_none() {
                chat.started = Some(Instant::now());
            }
            chat.notice = None;
        }
        if let Some(client) = &self.client {
            let prompt_id = client.prompt(
                session_id,
                text,
                prompt_cwd.as_deref(),
                prompt_effort.as_deref(),
                prompt_agents,
            );
            if let Some(chat) = self.sessions.get_mut(session_id) {
                chat.prompt_id = Some(prompt_id);
                // The folder locks with the first prompt out (piece 10 step
                // 6): the server records the session's folder then.
                chat.prompted = true;
            }
            self.pending_requests.insert(
                prompt_id,
                PendingRequest::Prompt {
                    session: session_id.to_string(),
                },
            );
            // Correction 1a: the sidebar list does NOT refresh here. The
            // engine answers `session/list` on its reader thread, before the
            // worker has written the user message to the log, so a new
            // running session is still missing. The refresh moved to the
            // first `step/start` of the turn (server_events.rs), once per
            // turn.
        }
        self.ensure_tick(cx);
        self.refresh_needle(cx);
        cx.notify();
    }

    /// The `/compact` command. It cleans the textarea like a prompt, answers
    /// a session with no messages without a round trip, waits in the queue
    /// while a turn runs, and otherwise dispatches `session/compact`. A
    /// loaded session that has not resumed yet resumes first — the compact
    /// rides the resume like a prompt (piece 10 step 4b): the engine does
    /// not have the session open, and a compact that beats the resume would
    /// answer the not-open error.
    ///
    /// `from_button`: the CONTEXT detail's "Compact now" button calls it
    /// with true. Then the text box is not cleaned or focused and
    /// `chat.draft` is not touched — whatever is typed there stays, since
    /// the button never wrote it. Everything else stays: the resume, the
    /// "Nothing to compact yet" notice, the queue while a turn runs.
    pub(crate) fn send_compact(
        &mut self,
        session_id: &str,
        instructions: Option<String>,
        from_button: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command = match &instructions {
            Some(text) => format!("/compact {text}"),
            None => "/compact".to_string(),
        };
        // The reopened-session case (Juan's): the window restarted, the
        // session was opened from the sidebar and carries no prompt yet.
        // The compact goes through the same path as a prompt: `session/resume`
        // first, and the resume's OK branch dispatches the carried command
        // (a failed resume keeps the text and shows its error, as a prompt's
        // does). A session that runs already waits in the queue below, like
        // a message.
        let needs_resume = self
            .sessions
            .get(session_id)
            .is_some_and(|chat| {
                chat.kind == SessionKind::Loaded && !chat.resumed && !chat.running
            });
        if needs_resume {
            if let Some(chat) = self.sessions.get_mut(session_id) {
                // From the button the draft stays as it is; the command
                // still rides the resume below.
                if !from_button {
                    chat.draft = command.clone();
                }
                chat.running = true;
                if chat.started.is_none() {
                    chat.started = Some(Instant::now());
                }
                chat.notice = None;
            }
            if let Some(client) = &self.client {
                let request_id =
                    client.request("session/resume", json!({ "sessionId": session_id }));
                self.pending_requests.insert(
                    request_id,
                    PendingRequest::Resume {
                        session: session_id.to_string(),
                        text: command,
                        // The text box carried the command only when the user
                        // typed it: the button's compact rides the resume
                        // without writing the box, so the resume OK must not
                        // touch it (or the draft) either.
                        from_text_box: !from_button,
                    },
                );
            } else {
                // No wire (layout tests): nothing can resume; leave the
                // session idle so Send stays usable.
                if let Some(chat) = self.sessions.get_mut(session_id) {
                    chat.running = false;
                }
            }
            self.ensure_tick(cx);
            self.refresh_needle(cx);
            cx.notify();
            return;
        }
        // The command is sent like a prompt: the textarea cleans with it.
        // From the button the text box and the draft stay as they are.
        if !from_button {
            self.textarea.update(cx, |s, cx| {
                s.clean(window, cx);
                s.focus(window, cx);
            });
            // Attachments task (Juan 2026-12-25): what cleans the box
            // clears the attachments.
            self.attachments.clear();
        }
        if let Some(chat) = self.sessions.get_mut(session_id) {
            if !from_button {
                chat.draft = String::new();
            }
            chat.repo_warning = None;
        }
        // A session with no messages has nothing to compact: the muted line
        // appears without a round trip to the engine.
        let has_messages = self
            .sessions
            .get(session_id)
            .is_some_and(|chat| chat.state.has_messages());
        if !has_messages {
            if let Some(chat) = self.sessions.get_mut(session_id) {
                let ch = chat.state.push_notice("Nothing to compact yet".to_string());
                self.sync(session_id, ch, cx);
            }
            return;
        }
        // While a turn runs, the compact waits in the queue like a message and
        // is recognised when its turn comes.
        if self
            .sessions
            .get(session_id)
            .is_some_and(|chat| chat.running)
        {
            if let Some(chat) = self.sessions.get_mut(session_id) {
                chat.queue.push(command);
            }
            cx.notify();
            return;
        }
        self.dispatch_compact(session_id, instructions, cx);
    }

    /// Send `session/compact` for `session_id`, marking it running so the
    /// footer shows the elapsed time and the button reads Stop; the engine's
    /// own status notifications confirm and end it.
    pub(crate) fn dispatch_compact(
        &mut self,
        session_id: &str,
        instructions: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = self.sessions.get_mut(session_id) {
            chat.running = true;
            if chat.started.is_none() {
                chat.started = Some(Instant::now());
            }
            chat.prompt_id = None;
        }
        if let Some(client) = &self.client {
            let params = match &instructions {
                Some(text) => json!({ "sessionId": session_id, "instructions": text }),
                None => json!({ "sessionId": session_id }),
            };
            let id = client.request("session/compact", params);
            self.pending_requests.insert(
                id,
                PendingRequest::Compact {
                    session: session_id.to_string(),
                },
            );
        }
        self.ensure_tick(cx);
        self.refresh_needle(cx);
        cx.notify();
    }

    /// A queued line that turns out to be `/compact` dispatches the compact;
    /// anything else is a prompt. (Unknown commands are rejected at Send and
    /// never queued, so they fall through to a prompt defensively.)
    pub(crate) fn dispatch_queued(&mut self, session_id: &str, text: &str, cx: &mut Context<Self>) {
        match classify_send(text) {
            SendKind::Compact(instructions) => self.dispatch_compact(session_id, instructions, cx),
            _ => self.dispatch_prompt(session_id, text, cx),
        }
    }

    /// A one-word `/…` that is not a known command: one muted line, and the
    /// text stays in the textarea (nothing is sent, nothing is cleared).
    pub(crate) fn reject_unknown_command(
        &mut self,
        session_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.sessions.get_mut(session_id) else {
            return;
        };
        let ch = chat.state.push_notice(format!("Unknown command: {text}"));
        self.sync(session_id, ch, cx);
    }

    /// One muted notice in the transcript — the shape a command that cannot
    /// run now (or `/help`) speaks with. The composer text is left alone, so a
    /// rejected command keeps its text for the user to edit or resend.
    fn push_muted_notice(
        &mut self,
        session_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.sessions.get_mut(session_id) else {
            return;
        };
        let ch = chat.state.push_notice(text.to_string());
        self.sync(session_id, ch, cx);
    }

    /// Empty the composer and close the popup — what a command that ran
    /// leaves behind (the input cleans with it, like a sent message).
    fn clear_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.textarea.update(cx, |s, cx| {
            s.clean(window, cx);
            s.focus(window, cx);
        });
        // Attachments task (Juan 2026-12-25): what clears the box clears
        // the attachments.
        self.attachments.clear();
        if let Some(chat) = self.active_chat_mut() {
            chat.draft = String::new();
        }
        self.popup.close();
        cx.notify();
    }

    /// `/folder`: the picker opens only while the session on screen still has
    /// no messages — the server records the folder on the first prompt, so a
    /// later choice would never land. After the first message the command says
    /// why in the muted line and keeps the text.
    fn run_folder_command(
        &mut self,
        session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let can_run = self
            .sessions
            .get(session_id)
            .is_some_and(|chat| chat.state.items.is_empty());
        if can_run {
            self.pick_folder(cx);
            self.clear_composer(window, cx);
        } else {
            self.push_muted_notice(
                session_id,
                "/folder works only before a session's first message",
                cx,
            );
        }
    }

    /// `/effort <level>`: low, high or xhigh set the effort; anything else —
    /// including a missing level — says the usage in the muted line and keeps
    /// the text.
    fn run_effort_command(
        &mut self,
        level: &str,
        session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match level {
            "low" | "high" | "xhigh" => {
                self.set_effort(level, cx);
                self.clear_composer(window, cx);
            }
            _ => {
                self.push_muted_notice(
                    session_id,
                    "/effort usage: /effort low | high | xhigh",
                    cx,
                );
            }
        }
    }

    /// `/help`: one muted notice listing the commands with their short
    /// descriptions; the composer clears with it.
    fn run_help_command(
        &mut self,
        session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = crate::popup::COMMANDS
            .iter()
            .map(|(name, desc)| format!("{name} — {desc}"))
            .collect::<Vec<_>>()
            .join("   ·   ");
        self.push_muted_notice(session_id, &format!("Commands:   {list}"), cx);
        self.clear_composer(window, cx);
    }

    /// Piece 10 step 7: return a session's queue to the composer — the
    /// queued texts in order, then the current draft, joined with a blank
    /// line, empty parts skipped; the queue ends empty. The session on
    /// screen gets the text in the textarea; a hidden session keeps it in
    /// its draft. `window` is `Some` when the caller runs inside a window
    /// update (Stop, Escape), where `cx.update_window` on the same window
    /// fails silently, so the window is used directly; `None` defers to
    /// `cx.update_window`, which works from the event pump's paths.
    pub(crate) fn return_queue_to_draft(
        &mut self,
        session_id: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let queued = match self.sessions.get_mut(session_id) {
            Some(chat) if !chat.queue.is_empty() => std::mem::take(&mut chat.queue),
            // Nothing queued: the composer keeps what it has.
            _ => return,
        };
        let is_active = self.active.as_deref() == Some(session_id);
        // The current draft joins last: on screen it lives in the textarea,
        // hidden it lives in the chat.
        let mut parts = queued;
        let draft = if is_active {
            // Attachments task (Juan 2026-12-25): the active draft goes
            // back in the stored form — text and markers — so the view's
            // attachments ride with it.
            self.composer_stored(cx)
        } else {
            self.sessions
                .get_mut(session_id)
                .map(|chat| std::mem::take(&mut chat.draft))
                .unwrap_or_default()
        };
        parts.push(draft);
        let text = parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if is_active {
            // Attachments task: the combined text splits — the text goes
            // to the box, the attachments to the view.
            let (text, attachments) = attachments::split(&text);
            self.attachments = attachments;
            let textarea = self.textarea.clone();
            if let Some(window) = window {
                textarea.update(cx, |s, cx| {
                    s.set_value(&text, window, cx);
                    s.focus(window, cx);
                });
            } else {
                let window_handle = self.window_handle;
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    textarea.update(cx, |s, cx| {
                        s.set_value(&text, window, cx);
                        s.focus(window, cx);
                    });
                });
            }
        } else {
            if let Some(chat) = self.sessions.get_mut(session_id) {
                chat.draft = text;
            }
        }
        cx.notify();
    }

    /// Stop (piece 10 step 7 rule 4): return the queue to the composer,
    /// then interrupt the running turn. `window` is the caller's, used
    /// directly because this runs inside a window update where
    /// `cx.update_window` on the same window fails silently. The 2026-12-26
    /// task: the texts still joining the running turn go back to the text
    /// box with the queue, in order — Stop cuts, and a join that was cut
    /// waits for the end like the queue.
    pub(crate) fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session_id) = self.active.clone() {
            // The joining texts join the queue at its front, so the box
            // receives them first, in order, with the queued texts.
            if let Some(chat) = self.sessions.get_mut(&session_id) {
                if !chat.joining.is_empty() {
                    let joining = std::mem::take(&mut chat.joining);
                    let mut queue = std::mem::take(&mut chat.queue);
                    queue.splice(0..0, joining);
                    chat.queue = queue;
                }
            }
            self.return_queue_to_draft(&session_id, Some(window), cx);
        }
        self.interrupt_active(cx);
    }

    /// The interrupt half of `stop`. Stop acts on the session on screen only
    /// (piece 10 step 4b). The 2026-12-26 task: "Send now" no longer shares
    /// it — a join never interrupts.
    pub(crate) fn interrupt_active(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.active.clone() else {
            return;
        };
        let running = self
            .sessions
            .get(&session_id)
            .is_some_and(|chat| chat.running);
        if running {
            if let Some(client) = &self.client {
                let request_id = client.interrupt(&session_id);
                self.pending_requests.insert(request_id, PendingRequest::Interrupt);
            }
            // An interrupt makes the server reject a pending approval
            // (the waiter fails closed); cancel the card now so it never
            // waits on an answer that can no longer arrive. The server's
            // `aborted` turn/end confirms it (piece 10 step 3).
            if let Some(chat) = self.sessions.get_mut(&session_id) {
                let mut ch = Changes::default();
                chat.state.cancel_pending_approvals(&mut ch);
                if !ch.approvals_changed.is_empty() {
                    cx.notify();
                }
            }
            // The server ends the turn with an interrupted assistant message
            // and an `idle` status; the UI follows those.
        }
    }

    /// The 2026-12-26 task: the "Send now" button beside Stop. The click
    /// notes the length of the active session's queue, calls the same
    /// `send` Enter calls, and only if the queue grew by one calls
    /// `send_now` with the last index: the queued message leaves for the
    /// running turn as a join (`session/steer`), and the turn is NOT
    /// interrupted. A slash command or a warning leaves the queue as it
    /// was, so they join nothing.
    pub(crate) fn send_now_from_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let queue_len = |view: &ChatView| view.active_chat().map_or(0, |chat| chat.queue.len());
        let before = queue_len(self);
        let text = self.composer_stored(cx);
        self.send(&text, window, cx);
        let after = queue_len(self);
        if after == before + 1 {
            self.send_now(after - 1, cx);
        }
    }

    /// The 2026-12-26 task: "Send now" — the queue row's text leaves the
    /// queue and joins the running turn at its next step: `session/steer`,
    /// no interrupt. The row is drawn in the queue card as a joining row
    /// ("Joins at the next step") until the matching `user/message` event
    /// draws the bubble. With no wire (layout tests) nothing can join, so
    /// the text waits in the queue at the front, as it did.
    pub(crate) fn send_now(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            return;
        };
        let text = self
            .sessions
            .get_mut(&active)
            .and_then(|chat| {
                if index < chat.queue.len() {
                    Some(chat.queue.remove(index))
                } else {
                    None
                }
            });
        let Some(text) = text else {
            return;
        };
        self.join_session(&active, text, cx);
    }

    /// The 2026-12-26 task: put `text` in the session's `joining` list and
    /// ask the engine to join it to the running turn. `accepted: false`, an
    /// error or no answer send it back to the front of the queue (the
    /// response handler); with no wire (layout tests) it waits in the queue
    /// at the front, as it did.
    fn join_session(&mut self, session_id: &str, text: String, cx: &mut Context<Self>) {
        if let Some(client) = &self.client {
            if let Some(chat) = self.sessions.get_mut(session_id) {
                chat.joining.push(text.clone());
            }
            let request_id = client.steer(session_id, &text);
            self.pending_requests.insert(
                request_id,
                PendingRequest::Steer {
                    session: session_id.to_string(),
                    text,
                },
            );
        } else {
            // No wire (layout tests): nothing can join; the text waits in
            // the queue as it did.
            if let Some(chat) = self.sessions.get_mut(session_id) {
                chat.queue.insert(0, text);
            }
        }
        cx.notify();
    }

    /// Piece 10 step 7 rule 7: "x" on a queue row removes it.
    pub(crate) fn drop_queued(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            return;
        };
        if let Some(chat) = self.sessions.get_mut(&active) {
            if index < chat.queue.len() {
                chat.queue.remove(index);
            }
        }
        cx.notify();
    }

    pub(crate) fn on_stop(&mut self, _action: &Stop, window: &mut Window, cx: &mut Context<Self>) {
        // Close-card task (Juan 2026-12-31): Escape with the close card
        // open cancels it — the window stays — and does not stop a running
        // turn.
        if self.close_card.is_some() {
            self.close_card = None;
            cx.notify();
            return;
        }
        // File panel part 1 (Juan 2026-12-24): Escape with the file panel
        // open closes it and does NOT stop a running turn.
        if self.file_panel.is_some() {
            self.close_file_panel(window, cx);
            return;
        }
        self.stop(window, cx);
    }

    /// Escape propagated out of the focused input (nothing to dismiss):
    /// stop the running turn.
    pub(crate) fn on_input_escape(
        &mut self,
        _action: &InputEscape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Close-card task (Juan 2026-12-31): Escape is Cancel on the close
        // card — the card goes away, the window stays, no turn stops.
        if self.close_card.is_some() {
            self.close_card = None;
            cx.notify();
            return;
        }
        // Rustia settings part 1 (Juan 2026-12-24): Escape with the settings
        // panel open closes it and does NOT stop a running turn.
        if self.settings_open {
            self.settings_open = false;
            cx.notify();
            return;
        }
        // File panel part 1 (Juan 2026-12-24): the settings panel is
        // checked first, as now; with the file panel open, Escape closes
        // it and does NOT stop a running turn.
        if self.file_panel.is_some() {
            self.close_file_panel(window, cx);
            return;
        }
        self.stop(window, cx);
    }

    /// Sessions task STEP 3: Ctrl+K — focus the sidebar's search field so a
    /// query can be typed from anywhere in the window.
    pub(crate) fn on_focus_session_search(
        &mut self,
        _action: &FocusSessionSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_search.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// Rustia settings part 1 (Juan 2026-12-24): Ctrl+, — open the settings
    /// panel over the chat column.
    pub(crate) fn on_open_settings(
        &mut self,
        _action: &OpenSettings,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_open = true;
        cx.notify();
    }

    /// The bigger New session button task (Juan 2026-12-24): Ctrl+N — a new
    /// session from anywhere in the window, the same as the sidebar's
    /// button.
    pub(crate) fn on_new_session(
        &mut self,
        _action: &NewSession,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.new_session(cx);
    }

    /// Rustia settings part 1 (Juan 2026-12-24): Ctrl+B — show or hide the
    /// sidebar.
    pub(crate) fn on_toggle_sidebar(
        &mut self,
        _action: &ToggleSidebar,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar = !self.sidebar;
        cx.notify();
    }

    /// Answer the approval card at `index` (piece 10 step 3). "Allow once"
    /// and "Allow for this task" ignore clicks within 500 ms of the card
    /// appearing — a click landing right as the card shows up is a misclick;
    /// Deny has no guard. The state refuses a second answer for the same
    /// request, and the client guards duplicates on the wire. Afterwards the
    /// keyboard goes back to the input, so Enter and Space can never
    /// re-trigger a button.
    pub(crate) fn answer_approval(
        &mut self,
        index: usize,
        choice: ApprovalChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if choice != ApprovalChoice::Deny {
            let shown_at = self
                .active_chat()
                .and_then(|chat| chat.approval_shown_at.get(&index).copied())
                .unwrap_or_else(Instant::now);
            if shown_at.elapsed() < Duration::from_millis(500) {
                return;
            }
        }
        let Some(request_id) = self
            .active_chat()
            .and_then(|chat| chat.state.items.get(index))
            .and_then(|item| item.approval.as_ref())
            .map(|card| card.request_id)
        else {
            return;
        };
        let allow = choice != ApprovalChoice::Deny;
        let answered = self
            .active_chat_mut()
            .is_some_and(|chat| chat.state.answer_approval(request_id, allow));
        if !answered {
            return; // already answered or cancelled: nothing goes out
        }
        if choice == ApprovalChoice::Turn {
            // The turn grant is active from this answer: the amber line
            // shows above the composer, and its count starts at zero — the
            // covered calls follow, each one an `approval/decided` with
            // decidedBy `turn-grant`.
            if let Some(chat) = self.active_chat_mut() {
                chat.state.turn_grant_active = true;
                chat.state.turn_grant_commands = 0;
            }
        }
        if let Some(client) = &self.client {
            client.answer(request_id, choice.outcome());
        }
        // Keep the keyboard in the input: a clicked button must not hold
        // focus, or Enter/Space would fire it again.
        self.textarea.update(cx, |s, cx| s.focus(window, cx));
        // The card's verdict clears the row's approval dot (piece 10 step
        // 4b).
        if let Some(active) = self.active.clone() {
            self.refresh_row(&active);
        }
        cx.notify();
    }

    /// The "Auto" permission selector's answer: on THAT session's chat —
    /// not the active one — answer the pending request with the turn grant
    /// ("Allow for this task"). If the state refuses (already answered or
    /// cancelled), stop. The keyboard never moves: no focus change here.
    pub(crate) fn auto_grant(
        &mut self,
        session_id: &str,
        request_id: i64,
        cx: &mut Context<Self>,
    ) {
        let answered = self
            .sessions
            .get_mut(session_id)
            .is_some_and(|chat| chat.state.answer_approval(request_id, true));
        if !answered {
            return;
        }
        // The turn grant is active from this answer, exactly as a manual
        // "Allow for this task" click arms it.
        if let Some(chat) = self.sessions.get_mut(session_id) {
            chat.state.turn_grant_active = true;
            chat.state.turn_grant_commands = 0;
        }
        if let Some(client) = &self.client {
            client.answer(request_id, ApprovalChoice::Turn.outcome());
        }
        self.refresh_row(session_id);
        cx.notify();
    }

    /// The turn grant's Revoke (piece: allow for this task): drop the grant
    /// at once. The window's state goes first — the amber line disappears —
    /// and the engine's grant flag with `approval/revoke`, whose `{}` ack
    /// needs no handling. The next covered ask asks again.
    pub(crate) fn revoke_grant(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.active.clone() else {
            return;
        };
        let Some(chat) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if !chat.state.turn_grant_active {
            return;
        }
        chat.state.turn_grant_active = false;
        chat.state.turn_grant_commands = 0;
        // The grant is gone: the session goes back to "Ask" — the next
        // covered ask asks again, and Auto no longer answers it by itself.
        chat.auto_approve = false;
        if let Some(client) = &self.client {
            let request_id =
                client.request("approval/revoke", json!({ "sessionId": session_id }));
            self.pending_requests.insert(request_id, PendingRequest::Revoke);
        }
        cx.notify();
    }

}
