//! Sessions task STEP 3: the sidebar's session actions — the search field
//! under "New session" (live row filter plus the debounced `session/search`),
//! the in-place rename, the archive toggle and the export, and the shared
//! row menu ("Rename", "Archive"/"Unarchive", "Export") that the right click
//! and the hover "⋯" button both open.
//!
//! The engine side of every ask is already there (`session/update`,
//! `session/search`, `session/export` — serve.rs); this module turns user
//! intent into requests and folds the answers back into the view.

use super::*;
use super::sidebar::folder_display;

/// Sessions task STEP 3: the pause after which a settled query of at least
/// [`SEARCH_MIN_QUERY_CHARS`] characters goes to `session/search`.
const SESSION_SEARCH_DEBOUNCE_MS: u64 = 300;
/// The engine's own floor: a shorter query is rejected, so the app never
/// sends one.
const SEARCH_MIN_QUERY_CHARS: usize = 3;
/// The engine caps the list at 30 sessions; the app asks for that many.
const SEARCH_MAX_LIMIT: u64 = 30;

/// One `session/search` hit: the session, the label the engine picked (the
/// custom title when there is one) and the snippet around the first match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchHit {
    pub(crate) session_id: String,
    pub(crate) label: String,
    pub(crate) snippet: String,
}

impl ChatView {
    // ------------------------------------------------------------------
    // The search field.
    // ------------------------------------------------------------------

    /// Every edit of the search field: sync the live row filter, bump the
    /// generation (older answers go stale) and — from three characters on —
    /// arm the debounced `session/search`. Below the floor the hits clear
    /// and nothing is asked.
    pub(crate) fn on_session_search_changed(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = self.session_search.read(cx).value().to_string();
        self.session_filter = value.clone();
        self.search_generation += 1;
        let generation = self.search_generation;
        if value.trim().chars().count() < SEARCH_MIN_QUERY_CHARS {
            if !self.search_hits.is_empty() {
                self.search_hits.clear();
                cx.notify();
            }
            return;
        }
        // The debounce: wait out the pause, then re-check on the main thread
        // that this ask is still the newest before sending it. A newer edit
        // bumps the generation and this ask dies here.
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            cx.background_executor()
                .timer(Duration::from_millis(SESSION_SEARCH_DEBOUNCE_MS))
                .await;
            let stale = this
                .update(cx, |view, _| view.search_generation != generation)
                .unwrap_or(true);
            if stale {
                return;
            }
            let _ = this.update(cx, |view, _| {
                view.ask_session_search(value, generation);
            });
        })
        .detach();
        cx.notify();
    }

    /// Send the `session/search` for `query`, registered so the answer
    /// routes back with its generation.
    pub(crate) fn ask_session_search(&mut self, query: String, generation: u64) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        let request_id = client.request(
            "session/search",
            json!({ "query": query, "limit": SEARCH_MAX_LIMIT }),
        );
        self.pending_requests.insert(
            request_id,
            PendingRequest::SessionSearch { query, generation },
        );
    }

    /// Fold a `session/search` answer. A late answer for an older query (or
    /// an older generation — the field moved on) is dropped instead of
    /// replacing the newer hits.
    pub(crate) fn on_session_search_response(
        &mut self,
        query: &str,
        generation: u64,
        result: Option<Value>,
        cx: &mut Context<Self>,
    ) {
        if self.search_generation != generation || self.session_filter != query {
            return;
        }
        let Some(result) = result else {
            // The engine rejected the query: the live filter stays, the
            // section stays empty.
            self.search_hits.clear();
            cx.notify();
            return;
        };
        let mut hits = Vec::new();
        if let Some(items) = result.get("items").and_then(Value::as_array) {
            for item in items {
                let Some(session_id) = item.get("sessionId").and_then(Value::as_str) else {
                    continue;
                };
                hits.push(SearchHit {
                    session_id: session_id.to_string(),
                    label: item
                        .get("label")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    snippet: item
                        .get("snippet")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                });
            }
        }
        self.search_hits = hits;
        cx.notify();
    }

    /// The "IN CONVERSATIONS" rows: the hits that the live filter does not
    /// already show (their label and folder do not match the query — they
    /// were found by their content alone), in the engine's order.
    pub(crate) fn conversation_hits(&self) -> Vec<&SearchHit> {
        let shown: Vec<&str> = self
            .rows
            .iter()
            .filter(|row| self.row_visible(row))
            .map(|row| row.id.as_str())
            .collect();
        self.search_hits
            .iter()
            .filter(|hit| !shown.contains(&hit.session_id.as_str()))
            .collect()
    }

    // ------------------------------------------------------------------
    // The row menu.
    // ------------------------------------------------------------------

    /// The menu the right click and the hover "⋯" button both open: Rename,
    /// Archive (or Unarchive) and Export for one session. Opening it closes
    /// the row's hover tooltip — the task: the tooltip closes when the menu
    /// opens. `can_archive` is false for a running or waiting session: its
    /// Archive entry comes back disabled.
    pub(crate) fn row_menu(
        mut menu: PopupMenu,
        weak: &WeakEntity<ChatView>,
        session_id: &str,
        archived: bool,
        can_archive: bool,
        _window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        // The tooltip goes away with the menu opening (both the pending
        // show and the drawn card). `row_hover` stays set: a "⋯" dropdown
        // needs its trigger element to survive or the Popover closes.
        if let Some(view) = weak.upgrade() {
            view.update(cx, |view, cx| {
                view.row_tooltip = None;
                view.row_tooltip_generation += 1;
                cx.notify();
            });
        }
        let id = session_id.to_string();
        let weak_rename = weak.clone();
        let id_rename = id.clone();
        menu = menu.item(
            PopupMenuItem::new("Rename")
                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    if let Some(view) = weak_rename.upgrade() {
                        view.update(cx, |view, cx| {
                            view.begin_rename(&id_rename, window, cx)
                        });
                    }
                }),
        );
        let weak_archive = weak.clone();
        let id_archive = id.clone();
        menu = menu.item(
            PopupMenuItem::new(if archived { "Unarchive" } else { "Archive" })
                .disabled(!archived && !can_archive)
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak_archive.upgrade() {
                        view.update(cx, |view, _| {
                            view.toggle_archive(&id_archive, !archived)
                        });
                    }
                }),
        );
        let weak_export = weak.clone();
        let id_export = id.clone();
        menu = menu.item(
            PopupMenuItem::new("Export").on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(view) = weak_export.upgrade() {
                    let label = view
                        .read(cx)
                        .rows
                        .iter()
                        .find(|row| row.id == id_export)
                        .map(|row| row.label.clone())
                        .unwrap_or_default();
                    view.update(cx, |view, cx| {
                        view.export_row(&id_export, &label, cx)
                    });
                }
            }),
        );
        menu
    }

    // ------------------------------------------------------------------
    // Rename.
    // ------------------------------------------------------------------

    /// Rename edits the label in place: the row's label becomes the rename
    /// text box, pre-filled with the current label and focused. Enter saves
    /// (`save_rename`), Esc cancels (`cancel_rename`); an empty text removes
    /// the custom title and brings back the automatic label.
    pub(crate) fn begin_rename(
        &mut self,
        session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = self
            .rows
            .iter()
            .find(|row| row.id == session_id)
            .map(|row| row.label.clone())
            .unwrap_or_default();
        self.renaming = Some(session_id.to_string());
        let input = self.rename_input.clone();
        input.update(cx, |s, cx| {
            s.set_value(label, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Enter on the rename field: save the text. Empty (or whitespace) text
    /// removes the custom title — the engine's empty title is the removal —
    /// and the automatic label comes back with the next list.
    pub(crate) fn save_rename(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session_id) = self.renaming.take() else {
            return;
        };
        let title = self.rename_input.read(cx).value().to_string();
        // The keyboard goes back to the composer, like after any sidebar
        // action that takes focus.
        self.textarea.update(cx, |s, cx| s.focus(window, cx));
        self.apply_session_title(&session_id, title.trim());
    }

    /// Esc on the rename field: cancel — the label stays as it was.
    pub(crate) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            self.textarea.update(cx, |s, cx| s.focus(window, cx));
            cx.notify();
        }
    }

    /// Ask the engine for a title change (`session/update`). The fresh list
    /// — and with it the row's label — arrives with the next `session/list`
    /// (the update response routes to `on_session_update_response`).
    pub(crate) fn apply_session_title(&mut self, session_id: &str, title: &str) {
        self.send_session_update(
            json!({ "sessionId": session_id, "title": title }),
            session_id,
        );
    }

    // ------------------------------------------------------------------
    // Archive.
    // ------------------------------------------------------------------

    /// The menu's Archive/Unarchive entry: ask the engine to flip the
    /// session's `archived` flag. A running or waiting session cannot be
    /// archived (the entry is disabled there); archiving the session on
    /// screen leaves it open — only its row leaves the list.
    pub(crate) fn toggle_archive(&mut self, session_id: &str, archived: bool) {
        self.send_session_update(
            json!({ "sessionId": session_id, "archived": archived }),
            session_id,
        );
    }

    /// Ask the engine to flip the session's archive flag through
    /// `session/update`; the response routes to `on_session_update_response`.
    pub(crate) fn send_session_update(&mut self, params: Value, session: &str) {
        let Some(client) = self.client.as_ref() else {
            // No engine (the layout tests build views without one): the
            // ask goes nowhere.
            return;
        };
        let request_id = client.request("session/update", params);
        self.pending_requests.insert(
            request_id,
            PendingRequest::SessionUpdate {
                session: session.to_string(),
            },
        );
    }

    /// Fold a `session/update` answer: on OK, refresh the list so the row
    /// carries the new title or the archive flag; on error, one muted line
    /// above the input of the session on screen.
    pub(crate) fn on_session_update_response(
        &mut self,
        _session: &str,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(error) = error {
            if let Some(chat) = self.active_chat_mut() {
                chat.notice = Some(format!("Could not save the change: {error}"));
            }
            cx.notify();
            return;
        }
        if result.is_some() {
            self.request_list(None);
        }
    }

    // ------------------------------------------------------------------
    // Export.
    // ------------------------------------------------------------------

    /// The menu's Export (and the `/export` command): write the session's
    /// Markdown to the download folder. The file name comes from the label
    /// plus the local date; the engine picks the final path (a taken name
    /// gains `-2`, `-3`, ...) and the answer shows it as one muted notice.
    pub(crate) fn export_row(
        &mut self,
        session_id: &str,
        label: &str,
        cx: &mut Context<Self>,
    ) {
        if self.client.is_none() {
            // No engine, nothing to export (the layout tests build views
            // without one).
            return;
        }
        // Owned before the task: the borrow of the row's label ends here.
        let session_id = session_id.to_string();
        let file_name = export_file_name(label);
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            // The download folder is computed off the main thread
            // (`xdg-user-dir` is a process); the request itself goes out on
            // the main thread, registered like every other ask.
            let dir = download_dir();
            let path = dir.join(file_name);
            let _ = this.update(cx, |view, _| {
                if let Some(client) = view.client.as_ref() {
                    let request_id = client.request(
                        "session/export",
                        json!({
                            "sessionId": session_id.clone(),
                            "path": path.to_string_lossy().to_string(),
                        }),
                    );
                    view.pending_requests.insert(
                        request_id,
                        PendingRequest::SessionExport { session: session_id },
                    );
                }
            });
        })
        .detach();
    }

    /// Fold the `session/export` answer: one muted line above the input of
    /// the session on screen — the final path on OK, the reason on error.
    pub(crate) fn on_export_response(
        &mut self,
        _session: &str,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let notice = match error {
            Some(error) => format!("Could not export the session: {error}"),
            None => {
                let Some(path) = result
                    .and_then(|r| r.get("path").and_then(Value::as_str).map(str::to_string))
                else {
                    return;
                };
                format!("Exported to {path}")
            }
        };
        if let Some(chat) = self.active_chat_mut() {
            chat.notice = Some(notice);
        }
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Row filtering and the snippet.
    // ------------------------------------------------------------------

    /// Whether the row shows in the list right now: archived rows leave the
    /// list unless the "Archived (n)" toggle shows them, and the filter
    /// (when there is one) matches on label and folder at once.
    pub(crate) fn row_visible(&self, row: &SessionRow) -> bool {
        if row.archived && !self.show_archived {
            return false;
        }
        row_matches_filter(row, &self.session_filter)
    }

    /// The number of archived sessions the "Archived (n)" toggle counts.
    pub(crate) fn archived_count(&self) -> usize {
        self.rows.iter().filter(|row| row.archived).count()
    }

    /// The "Archived (n)" toggle: show or hide the archived rows.
    pub(crate) fn toggle_show_archived(&mut self, cx: &mut Context<Self>) {
        self.show_archived = !self.show_archived;
        cx.notify();
    }
}

/// The live filter: empty shows everything; otherwise the row matches when
/// its label or its folder contains the filter, case-insensitive — both at
/// once, so one word can find a session by what it is called or where it
/// ran.
pub(crate) fn row_matches_filter(row: &SessionRow, filter: &str) -> bool {
    let filter = filter.trim().to_lowercase();
    if filter.is_empty() {
        return true;
    }
    row.label.to_lowercase().contains(&filter)
        || folder_display(&row.cwd).to_lowercase().contains(&filter)
}

/// Split a search snippet around the first case-insensitive occurrence of
/// the query: `(text, is_match)` spans, the match flagged so the section
/// draws it in cyan. A snippet without the match (the engine's window may
/// start mid-word) comes back as one span.
pub(crate) fn snippet_spans(snippet: &str, query: &str) -> Vec<(String, bool)> {
    let query = query.trim();
    if query.is_empty() {
        return vec![(snippet.to_string(), false)];
    }
    let snip: Vec<char> = snippet.chars().collect();
    let q: Vec<char> = query.chars().collect();
    if q.is_empty() || q.len() > snip.len() {
        return vec![(snippet.to_string(), false)];
    }
    for start in 0..=(snip.len() - q.len()) {
        if snip[start..start + q.len()]
            .iter()
            .zip(q.iter())
            .all(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
        {
            let before: String = snip[..start].iter().collect();
            let matched: String = snip[start..start + q.len()].iter().collect();
            let after: String = snip[start + q.len()..].iter().collect();
            let mut spans = Vec::new();
            if !before.is_empty() {
                spans.push((before, false));
            }
            spans.push((matched, true));
            if !after.is_empty() {
                spans.push((after, false));
            }
            return spans;
        }
    }
    vec![(snippet.to_string(), false)]
}

/// The download folder: `xdg-user-dir DOWNLOAD` names it; a missing tool, a
/// failing call or an empty answer falls back to `~/Downloads`.
pub(crate) fn download_dir() -> PathBuf {
    if let Ok(output) = std::process::Command::new("xdg-user-dir")
        .arg("DOWNLOAD")
        .output()
    {
        if output.status.success() {
            let dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !dir.is_empty() {
                return PathBuf::from(dir);
            }
        }
    }
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join("Downloads")
}

/// The export file name: the label with everything that is not a letter,
/// digit, space, `-` or `_` turned into a `-`, runs of `-` collapsed and
/// ends trimmed — or `session` when the label has nothing left — plus the
/// local date, as `name-YYYY-MM-DD.md`.
pub(crate) fn export_file_name(label: &str) -> String {
    let mut name = String::new();
    let mut dash = false;
    for c in label.chars() {
        if c.is_alphanumeric() || c == ' ' {
            if dash && !name.is_empty() {
                name.push('-');
            }
            dash = false;
            name.push(c);
        } else if c == '-' || c == '_' {
            name.push(c);
            dash = false;
        } else {
            if !name.is_empty() {
                dash = true;
            }
        }
    }
    let name = name.trim().to_string();
    let name = if name.is_empty() {
        "session".to_string()
    } else {
        name
    };
    format!("{name}-{}.md", local_date_string())
}

/// The local date as `YYYY-MM-DD`, from the same clock the sidebar's group
/// headers use.
pub(crate) fn local_date_string() -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let (year, month, day) =
        civil_from_days(local_day_number(now_ms, local_utc_offset_secs()));
    format!("{year:04}-{month:02}-{day:02}")
}