//! The composer's input: the text changes, the file requests, the popups and tokens, the stored text and the attachments.
use super::*;

impl ChatView {

    /// The text box changed: work out which popup (if any) the caret sits in
    /// and open it. A `@` token opens the file list — a query the engine has
    /// not answered yet goes out as `files/list`; the same query keeps the rows
    /// already on screen. A leading `/` with no space opens the command list,
    /// filtered locally. Anything else closes the popup.
    pub(super) fn on_text_changed(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let text = self.textarea.read(cx).value().to_string();
        let cursor = self.textarea.read(cx).cursor();
        match popup::detect_popup(&text, cursor) {
            None => {
                if self.popup.is_open() {
                    self.popup.close();
                }
            }
            Some(detect) if detect.kind == popup::PopupKind::Files => {
                let same_query = self.popup.kind == Some(popup::PopupKind::Files)
                    && self.popup.query == detect.query;
                if same_query {
                    // Keep the rows and any answer in flight; only the token
                    // bounds may have moved.
                    self.popup.detect = Some(detect);
                } else {
                    self.popup.open_files(detect.clone());
                    self.request_file_list(&detect.query);
                }
            }
            Some(detect) => {
                self.popup.open_commands(detect.clone());
                let items = popup::command_items(&detect.query);
                self.popup.set_items(items);
            }
        }
    }

    /// Ask the engine for the `@` candidates. The answer is routed by its id
    /// back to `on_file_list_response`, which drops it if the query has moved
    /// on. Without a client (the layout test's window) there is nothing to ask.
    fn request_file_list(&mut self, query: &str) {
        let Some(client) = &self.client else {
            return;
        };
        let params = json!({ "cwd": self.files_cwd(), "query": query });
        let id = client.request("files/list", params);
        self.popup.request_id = Some(id);
        self.pending_requests
            .insert(id, PendingRequest::FileList { query: query.to_string() });
    }

    /// Accept the selected row: a file mention goes into the text as plain
    /// `@path` (a directory keeps the list open inside it — no trailing space —
    /// a file closes it), a command inserts `/name ` for the user to send.
    pub(super) fn accept_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detect) = self.popup.detect.clone() else {
            self.popup.close();
            return;
        };
        match self.popup.kind {
            Some(popup::PopupKind::Files) => {
                let Some(candidate) = self.popup.selected_candidate().cloned() else {
                    return;
                };
                let Some(mention) =
                    crate::mentions::format_file_mention(&candidate, detect.quoted)
                else {
                    // A path with a quote or a control char cannot be a mention;
                    // leave the popup as it is.
                    return;
                };
                let insert = if candidate.is_dir {
                    mention
                } else {
                    format!("{mention} ")
                };
                self.replace_token(&detect, &insert, window, cx);
            }
            Some(popup::PopupKind::Commands) => {
                let Some(command) = self.popup.selected_command().map(str::to_string)
                else {
                    return;
                };
                self.replace_token(&detect, &format!("/{command} "), window, cx);
            }
            None => {}
        }
    }

    /// Replace the token slice with `insert` and re-evaluate the popup. The
    /// textarea's `replace` is silent — it emits no Change — so the popup is
    /// refreshed by hand: a directory mention reopens the list inside it, a
    /// file mention (now followed by a space) closes it.
    fn replace_token(
        &mut self,
        detect: &popup::PopupDetect,
        insert: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = detect.token_start.min(detect.token_end);
        let end = detect.token_end.max(start);
        self.textarea.update(cx, |s, cx| {
            s.set_selected_range(start..end, cx);
            s.replace(insert.to_string(), window, cx);
        });
        self.on_text_changed(window, cx);
        cx.notify();
    }

    /// Close the popup (Escape, or a click elsewhere).
    pub(super) fn popup_close(&mut self, cx: &mut Context<Self>) {
        if self.popup.is_open() {
            self.popup.close();
            cx.notify();
        }
    }

    /// Move the popup's selection (Up/Down).
    pub(super) fn popup_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.popup.move_selection(delta);
        cx.notify();
    }

    /// Attachments task (Juan 2026-12-25), the view's first of the two
    /// helpers that join and split: the stored form of what the text box
    /// holds now — the box's text, then the attachments' markers after a
    /// blank line. Send, the queue and the drafts read it; the markers
    /// never show in the box.
    pub(crate) fn composer_stored(&self, cx: &App) -> String {
        attachments::join(&self.textarea.read(cx).value(), &self.attachments)
    }

    /// Attachments task: the stored form into the text box — the box's
    /// text and the view's attachments. A session change and every path
    /// that puts stored text in the box read it; what the text loses to
    /// the markers, the attachments carry.
    pub(crate) fn set_composer_stored(
        &mut self,
        stored: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, attachments) = attachments::split(stored);
        self.textarea
            .update(cx, |s, cx| s.set_value(&text, window, cx));
        self.attachments = attachments;
    }

    /// Attachments task part 2 (Juan 2026-12-25): the paths a drop or the
    /// "+" button brought become attachments — nothing is copied. An image
    /// (png, jpg, jpeg, webp, gif) goes through [`save_pasted_image`] like
    /// a pasted one; everything else, folders included, becomes an
    /// [`Attachment::File`] with its absolute path. The same path twice is
    /// added once, and an image whose bytes equal an attached image's is
    /// skipped — the same image dropped twice adds once (the attachments
    /// fix, Juan 2026-12-25). A path a marker cannot hold shows the usual
    /// notice. The attachments live on the view, so with no session open
    /// they still go to the start card's box.
    pub(crate) fn add_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in paths {
            // A relative path becomes absolute against the process cwd —
            // a marker holds absolute paths only.
            let path = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(&path))
                    .unwrap_or(path)
            };
            // The same path twice is added once.
            if self.attachments.iter().any(|held| held.path() == &path) {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.to_lowercase());
            let image = !path.is_dir()
                && ext
                    .as_deref()
                    .is_some_and(|ext| matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "gif"));
            if image {
                let ext = ext.as_deref().unwrap_or("png");
                let bytes = match std::fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        self.attach_notice(&format!("Could not save the image: {error}"), cx);
                        continue;
                    }
                };
                // The same image dropped twice adds once: the second
                // drop's bytes equal the attached image's.
                if self.image_attached(&bytes) {
                    continue;
                }
                match composer::save_pasted_image(&bytes, ext) {
                    Ok(name) => match images::images_dir() {
                        Some(dir) => {
                            self.attachments.push(Attachment::Image(dir.join(name)));
                        }
                        None => {
                            self.attach_notice("Could not save the image", cx);
                        }
                    },
                    Err(error) => {
                        self.attach_notice(&format!("Could not save the image: {error}"), cx);
                    }
                }
            } else if attachments::file_marker_ok(&path.to_string_lossy()) {
                self.attachments.push(Attachment::File(path));
            } else {
                self.attach_notice(
                    &format!(
                        "Cannot attach {}: the path cannot go in a marker",
                        path.display()
                    ),
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Whether an image with these bytes is already attached — the same
    /// image dropped twice gives one card (the attachments fix, Juan
    /// 2026-12-25). An unreadable card never counts as a duplicate.
    fn image_attached(&self, bytes: &[u8]) -> bool {
        self.attachments.iter().any(|held| match held {
            Attachment::Image(path) => {
                std::fs::read(path).is_ok_and(|held_bytes| held_bytes == bytes)
            }
            Attachment::File(_) => false,
        })
    }

    /// Attachments task part 2: the "+" button — the file picker, files
    /// only, several allowed. The chosen paths become attachments like a
    /// drop's; cancel does nothing; an error or no picker shows the usual
    /// notice.
    pub(crate) fn attach_files_prompt(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files".into()),
        };
        let answer = cx.prompt_for_paths(options);
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let result = answer.await;
            let Some(view) = weak.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(Some(paths))) => view.update(cx, |view, cx| view.add_paths(paths, cx)),
                // Cancel does nothing.
                Ok(Ok(None)) => {}
                _ => view.update(cx, |view, cx| {
                    view.attach_notice("Could not open the file picker", cx)
                }),
            }
        })
        .detach();
    }

    /// The usual notice — the muted line above the composer, as the paste
    /// flow's errors show it.
    fn attach_notice(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            chat.notice = Some(text.to_string());
        }
        cx.notify();
    }

}
