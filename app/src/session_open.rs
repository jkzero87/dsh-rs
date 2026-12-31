//! The opening of sessions: new session, folder picking, opening a session and activating it.
use super::*;

impl ChatView {

    /// "New session" (piece 10 step 4b): a fresh `session-<uuid>` chat on
    /// screen with an empty draft. The transcript stays empty until the
    /// first message; the row appears in the sidebar once the list refresh
    /// brings it back.
    pub(super) fn new_session(&mut self, cx: &mut Context<Self>) {
        // Settings task part 1: New session closes the settings panel.
        self.settings_open = false;
        let id = new_session_id();
        // Settings task part 1: the effort and the permission come from the
        // settings, never inherited from the session on screen; `main`
        // overrides the effort with `--effort` when it was given. The folder
        // is the pinned one when "Always this one", else the last folder
        // used (today's behaviour: the folder on screen).
        let effort = self.default_effort.clone();
        let folder = match self.settings.folder.as_deref().filter(|f| !f.is_empty()) {
            Some(folder) => Some(folder.to_string()),
            None => self
                .active
                .as_deref()
                .and_then(|id| self.sessions.get(id))
                .and_then(|chat| chat.folder.clone()),
        };
        // The 2026-12-22 audit: a new session that uses a folder remembers
        // it as the last folder used.
        if let Some(folder) = folder.as_deref() {
            last_folder::remember(folder);
        }
        // Review task: the creation half is shared with `start_review`.
        self.create_session(id, folder, effort, String::new(), cx);
    }

    /// Review task: create a `Created` session with `folder`, `effort` and
    /// `draft`, put it on screen and refresh the list. `new_session` and
    /// `start_review` share it; the draft lands in the composer through
    /// `activate` (piece 10 step 4b).
    pub(super) fn create_session(
        &mut self,
        id: String,
        folder: Option<String>,
        effort: String,
        draft: String,
        cx: &mut Context<Self>,
    ) {
        let mut chat = SessionChat::new(
            ChatState::new(self.cwd.clone()),
            SessionKind::Created,
            folder,
            effort,
        );
        chat.auto_approve = self.settings.auto_approve;
        chat.draft = draft;
        self.sessions.insert(id.clone(), chat);
        self.activate(&id, cx);
        // Refresh rule (piece 10 step 4b): a new session refreshes the list.
        self.request_list(None);
        cx.notify();
    }

    /// Piece 10 step 6: the folder control's button. A directories-only
    /// picker; the session on screen takes the first folder chosen, while
    /// it still has no messages — a late answer never overwrites a session
    /// that has started, because the server records the folder on the
    /// first prompt.
    pub(super) fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.active.clone() else {
            return;
        };
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the session's folder".into()),
        };
        let answer = cx.prompt_for_paths(options);
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(path) = paths.first() else {
                return;
            };
            let folder = path.to_string_lossy().into_owned();
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.update(cx, |view, cx| {
                if let Some(chat) = view.sessions.get_mut(&session_id) {
                    if chat.state.items.is_empty() {
                        chat.folder = Some(folder.clone());
                        chat.state.set_cwd(folder.clone());
                        // The 2026-12-22 audit: the folder a new session
                        // uses is remembered for the next start.
                        last_folder::remember(&folder);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A sidebar row was clicked (piece 10 step 4b). A session whose log was
    /// never folded in loads it with `session/events`; the transcript shows
    /// empty until the answer lands. The session's own draft returns to the
    /// textarea.
    pub(super) fn open_session(&mut self, id: &str, cx: &mut Context<Self>) {
        // Settings task part 1: opening a session closes the settings panel.
        if self.settings_open {
            self.settings_open = false;
            cx.notify();
        }
        if self.active.as_deref() == Some(id) {
            return;
        }
        let needs_load = !self
            .sessions
            .get(id)
            .is_some_and(|chat| chat.loaded);
        if needs_load {
            let cwd = self.cwd.clone();
            // Piece 10 step 6: a loaded session's folder is the sidebar
            // row's — the log's header carries it — and the transcript
            // folds tool paths relative to it.
            let folder = self
                .rows
                .iter()
                .find(|row| row.id == id)
                .map(|row| row.cwd.clone())
                .filter(|cwd| !cwd.is_empty());
            let default_effort = self.default_effort.clone();
            self.sessions.entry(id.to_string()).or_insert_with(|| {
                SessionChat::new(
                    ChatState::new(folder.clone().unwrap_or(cwd)),
                    SessionKind::Loaded,
                    folder,
                    default_effort,
                )
            });
            if let Some(client) = &self.client {
                let request_id = client.request("session/events", json!({ "sessionId": id }));
                self.pending_requests.insert(
                    request_id,
                    PendingRequest::Events {
                        session: id.to_string(),
                    },
                );
            }
        }
        self.activate(id, cx);
    }

    /// Make `id` the session on screen: the outgoing draft goes back to its
    /// session, the transcript resets to the incoming one, and the textarea
    /// carries the incoming draft (piece 10 step 4b).
    pub(super) fn activate(&mut self, id: &str, cx: &mut Context<Self>) {
        // The outgoing draft returns to its session before anything changes.
        if let Some(current) = self.active.clone() {
            if current != id {
                // File panel part 1: the session change closes the panel —
                // the file it showed belongs to the session left.
                self.file_panel = None;
                // Attachments task: the draft goes back in the stored form
                // — text and markers — so the attachments ride with it.
                let draft = self.composer_stored(cx);
                if let Some(chat) = self.sessions.get_mut(&current) {
                    chat.draft = draft;
                }
            }
        }
        self.active = Some(id.to_string());
        let count = self
            .sessions
            .get(id)
            .map(|chat| chat.state.items.len())
            .unwrap_or(0);
        self.scroller.update(cx, |s, cx| {
            s.reset(count, cx);
            s.scroll_to_end(cx);
        });
        let draft = self
            .sessions
            .get(id)
            .map(|chat| chat.draft.clone())
            .unwrap_or_default();
        // Attachments task: the incoming draft splits here — the text goes
        // to the box, the attachments to the view — so another session
        // never carries them.
        let (text, attachments) = attachments::split(&draft);
        self.attachments = attachments;
        let textarea = self.textarea.clone();
        let window_handle = self.window_handle;
        // A click runs inside `update_window`, so the window is already being
        // updated and a second `update_window` on it fails; defer the composer
        // write to when the click has ended and the window is free.
        cx.defer(move |cx| {
            if let Err(error) = cx.update_window(window_handle, |_, window, cx| {
                textarea.update(cx, |s, cx| {
                    s.set_value(text, window, cx);
                    s.focus(window, cx);
                });
            }) {
                eprintln!("activate: the composer write failed: {error}");
            }
        });
        // The 2026-12-26 task: opening another session jumps the needle to
        // its value with `v = 0` — no spring across sessions, and the
        // incoming session's sweep never crosses over.
        self.needle_sweep = None;
        let now = Instant::now();
        let target = self.needle_target(now);
        self.needle.x = target;
        self.needle.v = 0.0;
        // The dock task: the second needle jumps with it — its agent's
        // rate during a pair turn, 0 outside one.
        let target_b = self.pair_live_rates(now).map_or(0.0, |(_, b)| b.unwrap_or(0.0));
        self.needle_b.x = target_b;
        self.needle_b.v = 0.0;
        self.needle_last = now;
        self.needle_last_target = target;
        self.refresh_needle_number(now, true);
        self.refresh_needle(cx);
        // The 2026-12-26 task (repaired): the lamp restarts with the
        // session on screen — the cycle clears the answer of the session
        // left, and a session that runs asks at once again, so returning
        // to it never leaves no loop asking.
        self.restart_pulse(cx);
        cx.notify();
    }

}
