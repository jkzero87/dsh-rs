//! File panel part 1 (Juan 2026-12-24): a click on a file in the chat opens
//! it, read only, at the right of the chat.
//!
//! The panel holds one file: its path, the first line to show (from 1), the
//! content — Loading, the lines, or one message — and the list's scroll
//! handle. [`ChatView::open_file`] sets the panel to Loading and reads the
//! file on the background executor; the answer lands only while the panel is
//! still open on this path. The header (44 px) carries the file name in bold
//! nn_ink, its folder in the muted ink cut at its beginning, the number of
//! lines and the ✕ that closes the panel; the body is a `uniform_list` of
//! 20 px rows in [`theme::MONO`] at 13 px — the line number right-aligned in
//! a fixed width in the muted ink, the text in nn_ink on one line cut at the
//! right. A message draws centred in the muted ink.
//!
//! File panel part 2 (Juan 2026-12-24): the panel marks the lines the
//! file's `edit` calls changed — a 3 px bar and a light fill on the
//! changed rows, "N changes" with ‹ › arrows in the header — and follows
//! the file: a loop checks its modified time, size and edit count once a
//! second and reads it again when any of them changed.
//!
//! Not in this part: dragging the panel's width, comments, syntax
//! colours, horizontal scroll, marks for `write` calls or for files
//! changed by bash.

use std::ops::Range;

use super::state::FileEdit;
use super::*;

/// The panel reads up to this many bytes; a bigger file gets the "larger
/// than 2 MB" message instead of a read.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// The header's height, px.
const HEADER_HEIGHT: f32 = 44.;
/// A body row's height, px.
const ROW_HEIGHT: f32 = 20.;
/// A body row's font size, px.
const ROW_FONT_SIZE: f32 = 13.;
/// The line number column's width, px: right-aligned, muted.
const GUTTER_WIDTH: f32 = 52.;
/// The panel's share of the room and its floor, px: under the floor the
/// panel takes the whole room and the chat column is not drawn.
const ROOM_FRACTION: f32 = 0.45;
pub(crate) const MIN_PANEL_WIDTH: f32 = 360.;
/// File panel part 2: how often the follow loop checks the open file —
/// its modified time and size and the number of the session's edits of
/// it.
const FOLLOW_INTERVAL: Duration = Duration::from_secs(1);

/// What the panel shows: the read in flight, its lines, or one message.
pub(crate) enum FileContent {
    Loading,
    Lines(Vec<String>),
    Message(String),
}

/// The file the panel shows: its path, the first line (from 1), the content
/// and the list's scroll handle.
pub(crate) struct FilePanel {
    pub path: String,
    pub line: usize,
    pub content: FileContent,
    pub scroll: UniformListScrollHandle,
    /// True from `open_file` until the render gives the root focus once, on
    /// the first frame after the panel opens.
    pub needs_focus: bool,
    /// File panel part 2: the number of this opening — every `open_file`
    /// takes a new one. The follow loop ends when the panel is closed or
    /// its number is another, so one loop lives per open file.
    pub token: usize,
    /// File panel part 2: the lines the file's edits changed, line
    /// indexes from 0, sorted and merged. Empty while the file shows no
    /// lines or none of its edits has a mark.
    pub ranges: Vec<Range<usize>>,
    /// File panel part 2: the file's modified time and size at the last
    /// read, `None` while the file is not there. The follow loop
    /// compares them with the file's now to decide when to read again.
    pub meta: Option<(SystemTime, u64)>,
    /// File panel part 2: the number of the session's edits of the file
    /// at the last read. The follow loop compares it with `edits_of`.
    pub edit_count: usize,
    /// File panel part 2: the range the header's arrows stand on, for
    /// the previous and the next. `None` until the first arrow click.
    pub current_range: Option<usize>,
    /// File panel part 3: the selected lines — the line where the
    /// selection began and the line where it ends, indexes from 0, in any
    /// order. `None` when no line is selected; the follow loop clears it
    /// when it replaces the lines.
    pub selected: Option<(usize, usize)>,
}

/// The panel's width at a room of `room` px — the window width minus the
/// sidebar (0 when it is hidden): the smaller of 45% of the room and the
/// room minus [`theme::CHAT_MIN_WIDTH`]. Under 360 px the panel takes the
/// whole room and the chat column is not drawn, so the width is the room
/// itself.
///
/// File panel part 3: a saved preference replaces the 45% share — it is
/// clamped to 360..=the room minus the chat's floor. Under the floor the
/// panel takes the whole room whatever the preference says.
pub(crate) fn panel_width(room: f32, preference: Option<f32>) -> f32 {
    let max = room - theme::CHAT_MIN_WIDTH;
    if max < MIN_PANEL_WIDTH {
        return room;
    }
    match preference {
        None => (room * ROOM_FRACTION).min(max),
        Some(preference) => preference.clamp(MIN_PANEL_WIDTH, max),
    }
}

/// File panel part 2: what one background read answers — the lines with
/// each tab as 4 spaces, the changed ranges on the raw text (before the
/// tabs become spaces) and the file's modified time and size, `None` for
/// either when the file is not there.
///
/// File panel part 3: the raw text itself, so an opening with one edit
/// can find its line without a second read.
struct Measured {
    lines: Vec<String>,
    ranges: Vec<Range<usize>>,
    meta: Option<(SystemTime, u64)>,
    text: String,
}

/// The file's modified time and size, `None` when it is not there or the
/// metadata cannot be read — the follow loop compares it across checks.
fn file_meta(path: &str) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Read `path` for the panel, with the session's edits of it: the lines
/// with each tab as 4 spaces, the changed ranges on the raw text before
/// the tabs become spaces, and the file's modified time and size. The
/// size is checked before reading; a NUL byte or invalid UTF-8 is not a
/// text file.
fn read_and_measure(path: &str, edits: &[FileEdit]) -> Result<Measured, String> {
    let meta = std::fs::metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "This file is not there any more.".to_string()
        } else {
            e.to_string()
        }
    })?;
    if meta.len() > MAX_FILE_BYTES {
        return Err("This file is larger than 2 MB.".to_string());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.contains(&0) {
        return Err("This is not a text file.".to_string());
    }
    let text =
        String::from_utf8(bytes).map_err(|_| "This is not a text file.".to_string())?;
    Ok(Measured {
        lines: text
            .lines()
            .map(|line| line.replace('\t', "    "))
            .collect(),
        ranges: changed_lines(&text, edits),
        meta: Some((meta.modified().unwrap_or(UNIX_EPOCH), meta.len())),
        text,
    })
}

/// File panel part 2: the lines the edits changed — line indexes from 0,
/// sorted, with ranges that touch or overlap joined into one.
///
/// For each edit, the beginning and the end `new` shares with `old` are
/// cut from `new`, by chars and never past the shorter of the two; an
/// edit with nothing left — it only removed text — leaves no mark. The
/// whole `new` is then found in the text: with `all`, every place;
/// without it, the place only when `new` appears exactly once (a later
/// edit may have replaced it, and then no mark is right). The mark
/// covers the lines that hold the part left after the cut.
pub(crate) fn changed_lines(text: &str, edits: &[FileEdit]) -> Vec<Range<usize>> {
    let text_chars: Vec<char> = text.chars().collect();
    let mut marks: Vec<Range<usize>> = Vec::new();
    for edit in edits {
        let old: Vec<char> = edit.old.chars().collect();
        let new: Vec<char> = edit.new.chars().collect();
        if new.is_empty() {
            continue;
        }
        // The cut: what `new` shares with `old` at its beginning and end.
        let limit = old.len().min(new.len());
        let mut prefix = 0;
        while prefix < limit && old[prefix] == new[prefix] {
            prefix += 1;
        }
        let mut suffix = 0;
        while suffix < limit - prefix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
        {
            suffix += 1;
        }
        let core = &new[prefix..new.len() - suffix];
        if core.is_empty() {
            // The edit only removed text: there is nothing to mark.
            continue;
        }
        // The places the whole `new` holds in the text.
        let mut places = Vec::new();
        if text_chars.len() >= new.len() {
            for start in 0..=(text_chars.len() - new.len()) {
                if text_chars[start..start + new.len()] == new[..] {
                    places.push(start);
                }
            }
        }
        // With `all`, every place; without it, the place only when
        // `new` appears exactly once — zero places or more than one
        // leave no mark, a later edit may have replaced it.
        let places: &[usize] = if edit.all || places.len() == 1 {
            &places
        } else {
            continue;
        };
        for &start in places {
            let from = start + prefix;
            let to = from + core.len();
            let first = line_of(&text_chars, from);
            let last = line_of(&text_chars, to - 1);
            marks.push(first..last + 1);
        }
    }
    // Sorted, with the touching or overlapping ranges joined into one.
    marks.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in marks {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// The line a char position at `pos` holds: the count of the `\n` before
/// it.
fn line_of(chars: &[char], pos: usize) -> usize {
    chars[..pos].iter().filter(|c| **c == '\n').count()
}

/// File panel part 3: the range the header's arrows land on — with no
/// current range, › (delta ≥ 0) takes the first and ‹ the last; with
/// one, the step wraps. `count` is never 0: the caller returns before
/// calling it when the file shows no ranges.
fn next_range(current: Option<usize>, count: usize, delta: isize) -> usize {
    match current {
        Some(current) => (current as isize + delta).rem_euclid(count as isize) as usize,
        None => {
            if delta >= 0 {
                0
            } else {
                count - 1
            }
        }
    }
}

impl ChatView {
    /// File panel part 1: open `path` at `line` (from 1) beside the chat.
    /// The panel goes to Loading and the read runs on the background
    /// executor; when the answer arrives it is dropped if the panel is
    /// closed or shows another opening, and otherwise the lines land with
    /// the first line scrolled to the top. A click on the file already
    /// open reads it again.
    ///
    /// File panel part 2: the read also computes the changed ranges from
    /// the session's edits of the file, and a follow loop checks once a
    /// second — on the background executor — the file's modified time and
    /// size and the number of the edits; when any of them changed the
    /// file is read again, without passing through Loading and without
    /// moving the scroll. One loop per opening: every `open_file` gives
    /// the panel a new token, and the loop ends when the panel is closed
    /// or its token is another.
    ///
    /// File panel part 3: `at` — what an `edit` row carries — and the
    /// read, on the background executor, finds the line to open at: with
    /// `at`, the first line of that edit's own range with 3 lines above
    /// it; without a range it opens at `line`, as before. No file is read
    /// while a row is drawn.
    pub(crate) fn open_file(
        &mut self,
        path: String,
        line: usize,
        at: Option<FileEdit>,
        cx: &mut Context<Self>,
    ) {
        self.file_panel_token += 1;
        let token = self.file_panel_token;
        let edits = self
            .active_chat()
            .map(|chat| chat.state.edits_of(&path))
            .unwrap_or_default();
        let edit_count = edits.len();
        self.file_panel = Some(FilePanel {
            path: path.clone(),
            line,
            content: FileContent::Loading,
            scroll: UniformListScrollHandle::new(),
            needs_focus: true,
            token,
            ranges: Vec::new(),
            meta: None,
            edit_count,
            current_range: None,
            selected: None,
        });
        cx.notify();
        let path_for_read = path.clone();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let measured = read_and_measure(&path_for_read, &edits);
                    // File panel part 3: the line to open at, found here
                    // on the background executor: with `at`, the first
                    // line of that edit's own range with 3 lines above
                    // it; otherwise the row's line.
                    let open_line = match (&measured, &at) {
                        (Ok(measured), Some(edit)) => changed_lines(
                            &measured.text,
                            std::slice::from_ref(edit),
                        )
                        .first()
                        .map_or(line, |range| range.start.saturating_sub(3) + 1),
                        _ => line,
                    };
                    // File panel part 3: the meta to keep — the read's
                    // own when it answered, `file_meta`'s when it ended
                    // in a message — taken here, on the background
                    // executor, in the same task as the read, so the
                    // follow loop does not read the same file again every
                    // second. A file that is not there still gives None,
                    // and is read again when it comes back.
                    let meta = match &measured {
                        Ok(measured) => measured.meta,
                        Err(_) => file_meta(&path_for_read),
                    };
                    (measured, open_line, meta)
                })
                .await;
            let (result, open_line, meta) = result;
            let _ = this.update(cx, |view, cx| {
                // Drop the answer when the panel is closed or shows
                // another opening; the panel may have moved on while the
                // read ran.
                let Some(panel) = view.file_panel.as_mut() else {
                    return;
                };
                if panel.path != path || panel.token != token {
                    return;
                }
                match result {
                    Ok(measured) => {
                        panel.content = FileContent::Lines(measured.lines);
                        panel.ranges = measured.ranges;
                        panel.meta = meta;
                        // The opened line goes to the top of the list.
                        panel.line = open_line;
                        panel
                            .scroll
                            .scroll_to_item_strict(
                                open_line.saturating_sub(1),
                                ScrollStrategy::Top,
                            );
                    }
                    Err(message) => {
                        panel.content = FileContent::Message(message);
                        panel.ranges = Vec::new();
                        panel.meta = meta;
                    }
                }
                cx.notify();
            });
            // File panel part 2: the follow loop. Once a second, the
            // file's modified time and size and the number of the
            // session's edits of it; when any of them changed, read the
            // file again and replace the lines and ranges without going
            // through Loading and without moving the scroll. The file
            // gone shows its message, and the loop keeps checking in
            // case it comes back. The loop ends when the panel is
            // closed or its token is another.
            loop {
                cx.background_executor().timer(FOLLOW_INTERVAL).await;
                let watched = match this.update(cx, |view, _| {
                    view.file_panel
                        .as_ref()
                        .filter(|panel| panel.token == token)
                        .map(|panel| (panel.path.clone(), panel.meta, panel.edit_count))
                }) {
                    Ok(Some(watched)) => watched,
                    _ => return,
                };
                let (path, meta_before, edit_count_before) = watched;
                let edits = match this.update(cx, |view, _| {
                    view.active_chat().map(|chat| chat.state.edits_of(&path))
                }) {
                    Ok(Some(edits)) => edits,
                    Ok(None) => Vec::new(),
                    Err(_) => return,
                };
                if edits.len() == edit_count_before {
                    let path_for_stat = path.clone();
                    let meta_now = cx
                        .background_executor()
                        .spawn(async move { file_meta(&path_for_stat) })
                        .await;
                    if meta_now == meta_before {
                        continue;
                    }
                }
                // Something changed: read the file again with the
                // session's edits as they are now.
                let edit_count = edits.len();
                let path_for_read = path.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let measured = read_and_measure(&path_for_read, &edits);
                        // File panel part 3: the meta to keep — the
                        // read's own when it answered, `file_meta`'s when
                        // it ended in a message — taken here, on the
                        // background executor, in the same task as the
                        // read, so the loop does not read the same file
                        // again every second. A file that is not there
                        // still gives None, and is read again when it
                        // comes back.
                        let meta = match &measured {
                            Ok(measured) => measured.meta,
                            Err(_) => file_meta(&path_for_read),
                        };
                        (measured, meta)
                    })
                    .await;
                let (result, meta) = result;
                let _ = this.update(cx, |view, cx| {
                    let Some(panel) = view.file_panel.as_mut() else {
                        return;
                    };
                    if panel.path != path || panel.token != token {
                        return;
                    }
                    match result {
                        Ok(measured) => {
                            panel.content = FileContent::Lines(measured.lines);
                            panel.ranges = measured.ranges;
                            panel.meta = meta;
                        }
                        Err(message) => {
                            panel.content = FileContent::Message(message);
                            panel.ranges = Vec::new();
                            panel.meta = meta;
                        }
                    }
                    panel.edit_count = edit_count;
                    panel.current_range = None;
                    // File panel part 3: the lines went under the
                    // selection — it clears with them.
                    panel.selected = None;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Close the file panel and give the focus back to the composer: when
    /// the panel took the place of the chat, the root focus took it; on
    /// closing, if the root focus still holds it, the text box takes it
    /// back. If another field (the session search, for one) holds the
    /// focus, it stays there.
    pub(crate) fn close_file_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.file_panel = None;
        if self.root_focus.is_focused(window) {
            self.textarea.update(cx, |textarea, cx| {
                textarea.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// File panel part 2: the header's ‹ and › — scroll to the previous
    /// or the next changed range, with 3 lines above it, and wrap: after
    /// the last comes the first. The panel remembers the range they stand
    /// on; from no range, › takes the first and ‹ the last.
    fn step_changed_range(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(panel) = self.file_panel.as_mut() else {
            return;
        };
        let count = panel.ranges.len();
        if count == 0 {
            return;
        }
        let next = next_range(panel.current_range, count, delta);
        panel.current_range = Some(next);
        // The range's first line goes to the top, with 3 lines above it.
        let target = panel.ranges[next].start.saturating_sub(3);
        panel.line = target + 1;
        panel
            .scroll
            .scroll_to_item_strict(target, ScrollStrategy::Top);
        cx.notify();
    }

    /// File panel part 3: a click on the line number cell of the line at
    /// index `ix` (from 0), `shift` saying whether the shift key was held.
    /// A plain click selects that line; a click on the only selected line
    /// clears the selection; shift + click extends the selection from the
    /// line where it began, and without a selection it is a plain click.
    fn click_line_number(&mut self, ix: usize, shift: bool, cx: &mut Context<Self>) {
        let Some(panel) = self.file_panel.as_mut() else {
            return;
        };
        panel.selected = match (panel.selected, shift) {
            // Extending from the line the selection began at.
            (Some((begin, _)), true) => Some((begin, ix)),
            // The only selected line clicked again: clear.
            (Some((begin, end)), false) if begin == end && begin == ix => None,
            // A plain click on any other line: select it alone.
            _ => Some((ix, ix)),
        };
        cx.notify();
    }

    /// File panel part 4: the header's "Ask" click. Builds the
    /// reference text for the selection ([`line_reference`]), puts a line
    /// break before it when the text box is not empty and does not end in
    /// one, inserts it at the text box's cursor, gives the text box the
    /// focus and clears the selection. When the panel takes the whole room
    /// the text box is not drawn behind it, so the panel closes too.
    fn ask_about_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((begin, end)) = self
            .file_panel
            .as_ref()
            .and_then(|panel| panel.selected)
        else {
            return;
        };
        // Everything the text needs, taken while the panel is borrowed.
        let mut text = match self.file_panel.as_ref() {
            Some(panel) => {
                let lines = match &panel.content {
                    FileContent::Lines(lines) => lines.as_slice(),
                    _ => &[],
                };
                line_reference(
                    &panel.path,
                    &self.files_cwd(),
                    begin.min(end) + 1,
                    begin.max(end) + 1,
                    lines,
                )
            }
            None => return,
        };
        // A line break before the text when the box is not empty and does
        // not end in one.
        let current = self.textarea.read(cx).value().to_string();
        if !current.is_empty() && !current.ends_with('\n') {
            text.insert(0, '\n');
        }
        // The panel takes the whole room: the text box is not visible behind
        // it, so the panel closes and the text box shows.
        let window_width = f32::from(window.bounds().size.width);
        let room = window_width
            - if self.sidebar {
                self.current_sidebar_width(window)
            } else {
                0.
            };
        let takes_all = panel_width(room, self.file_panel_width_pref) >= room;
        // The borrow of the panel ends here; now mutate.
        self.textarea.update(cx, |textarea, cx| {
            textarea.insert(text, window, cx);
            textarea.focus(window, cx);
        });
        if let Some(panel) = self.file_panel.as_mut() {
            panel.selected = None;
        }
        if takes_all {
            self.file_panel = None;
        }
        cx.notify();
    }

    /// The panel element: header over body, at `width` px, `None` when the
    /// panel is closed. `takes_all` says the panel takes the whole room —
    /// then it carries no drag handle, for there is nothing to drag. The
    /// caller places it in `body`, after the chat column, and keeps it out
    /// while the settings panel is open.
    pub(crate) fn file_panel_element(
        &self,
        weak: &WeakEntity<ChatView>,
        width: f32,
        takes_all: bool,
    ) -> Option<Div> {
        let panel = self.file_panel.as_ref()?;
        let path = std::path::Path::new(&panel.path);
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| panel.path.clone());
        let folder = path
            .parent()
            .map(|folder| folder.to_string_lossy().into_owned())
            .unwrap_or_default();
        let line_count = match &panel.content {
            FileContent::Lines(lines) => Some(lines.len()),
            _ => None,
        };

        let header = div()
            .h(px(HEADER_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .flex_shrink_0()
            // The file name, bold nn_ink. Cut at its end when the header is
            // tighter than the name — a long name, or a selection's "Ask"
            // button — so the ✕ at the right stays inside the window instead
            // of being pushed past it (review 2026-12-25).
            .child(
                div()
                    .min_w_0()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::nn_ink())
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(name),
            )
            // Its folder in the muted ink, cut at its beginning: the file
            // name is what matters.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis_start()
                    .text_color(theme::nn_dim_ink())
                    .child(folder),
            )
            // File panel part 4: with a selection, a small clickable text in
            // nn_cyan before "N changes" — "Ask 40" for one line, "Ask 40–52"
            // for several. Short, so a crowded header keeps the ✕ inside the
            // window (review 2026-12-25). Its click inserts the reference text
            // into the text box, focuses it and clears the selection.
            .when_some(panel.selected, |header, (begin, end)| {
                let (first, last) = (begin.min(end) + 1, begin.max(end) + 1);
                let label = if begin == end {
                    format!("Ask {first}")
                } else {
                    format!("Ask {first}–{last}")
                };
                header.child(
                    div()
                        .id("file-panel-ask")
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .text_color(theme::nn_cyan())
                        .on_click({
                            let weak = weak.clone();
                            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                if let Some(view) = weak.upgrade() {
                                    view.update(cx, |view, cx| {
                                        view.ask_about_selected(window, cx);
                                    });
                                }
                            }
                        })
                        .child(label)
                        // Observed like the ✕: the layout tests read the
                        // button's bounds to check it keeps its full text
                        // width and does not overlap its neighbours.
                        // Transparent in production.
                        .test_support(),
                )
            })
            // File panel part 2: "N changes" in the up colour before the
            // number of lines, then the ‹ › arrows that scroll to the
            // previous and the next changed range — once the read found
            // ranges.
            .when(!panel.ranges.is_empty(), |header| {
                header
                    .child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(theme::nn_model_up())
                            .child(format!(
                                "{} change{}",
                                panel.ranges.len(),
                                if panel.ranges.len() == 1 { "" } else { "s" }
                            )),
                    )
                    .child(
                        div()
                            .id("file-panel-prev-range")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_color(theme::nn_dim_ink())
                            .on_click({
                                let weak = weak.clone();
                                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    if let Some(view) = weak.upgrade() {
                                        view.update(cx, |view, cx| {
                                            view.step_changed_range(-1, cx);
                                        });
                                    }
                                }
                            })
                            .child("‹"),
                    )
                    .child(
                        div()
                            .id("file-panel-next-range")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_color(theme::nn_dim_ink())
                            .on_click({
                                let weak = weak.clone();
                                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                    if let Some(view) = weak.upgrade() {
                                        view.update(cx, |view, cx| {
                                            view.step_changed_range(1, cx);
                                        });
                                    }
                                }
                            })
                            .child("›"),
                    )
            })
            // The number of lines, once the read answered. It waits while a
            // selection is up: the header then carries the ask button and the
            // changed ranges, and the ✕ needs the room (review 2026-12-25).
            .when(panel.selected.is_none(), |header| {
                match line_count {
                    Some(count) => header.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(theme::nn_dim_ink())
                            .child(format!("{count} lines")),
                    ),
                    None => header,
                }
            })
            // The ✕ at the right: it closes the panel.
            .child(
                div()
                    .id("file-panel-close")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .text_color(theme::nn_dim_ink())
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.close_file_panel(window, cx);
                                });
                            }
                        }
                    })
                    .child("✕")
                    // Observed like the sidebar rows: the layout tests click
                    // the ✕ and read its bounds to check it stays inside the
                    // window. Transparent in production.
                    .test_support(),
            );

        let body: AnyElement = match &panel.content {
            FileContent::Loading => div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::nn_dim_ink())
                .child("Loading…")
                .into_any_element(),
            FileContent::Message(message) => div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::nn_dim_ink())
                .child(message.clone())
                .into_any_element(),
            FileContent::Lines(lines) => {
                let count = lines.len();
                let weak_rows = weak.clone();
                let list = uniform_list(
                    "file-panel-lines",
                    count,
                    move |range: Range<usize>, _window, cx| {
                        let Some(entity) = weak_rows.upgrade() else {
                            return Vec::new();
                        };
                        entity.read_with(cx, |view, _cx| {
                            let Some(panel) = view.file_panel.as_ref() else {
                                return Vec::new();
                            };
                            range.map(|ix| file_row(ix, panel, &weak_rows)).collect::<Vec<_>>()
                        })
                    },
                )
                .track_scroll(&panel.scroll)
                // The list has no height of its own: without size_full it
                // is 0 px high inside the plain div and nothing is drawn.
                .size_full();
                let probe = self.bounds_probe.clone();
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(list)
                    .on_prepaint(move |bounds, _, _| {
                        probe.borrow_mut().insert("file-panel-lines".into(), bounds);
                    })
                    .into_any_element()
            }
        };

        Some(
            div()
                .w(px(width))
                .h_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .bg(theme::nn_card_solid())
                .border_l_1()
                .border_color(theme::nn_line())
                // File panel part 3: a positioned parent, so the drag
                // handle's absolute strip sits on the panel's left edge.
                .relative()
                .child(header)
                .child(body)
                // File panel part 3: the drag handle on the panel's left
                // edge, last child so topmost — absent when the panel takes
                // the whole room.
                .when(!takes_all, |panel| {
                    panel.child(self.width_handle(WidthHandle::FilePanel, weak))
                }),
        )
    }
}

/// The number a row at index `ix` shows: the list holds the whole file from
/// its first line, so the number is `ix + 1`; `panel.line` is only for the
/// scroll.
pub(crate) fn row_number(ix: usize) -> usize {
    ix + 1
}

/// One body row: the line number right-aligned in a fixed width in the
/// muted ink, the text in nn_ink on one line cut at the right, with 12 px
/// between the number and the text.
///
/// File panel part 2: a changed row carries a 3 px bar in the up colour
/// at its left edge and the same colour at alpha 0.10 as fill; the other
/// rows keep the same 3 px empty, so the text does not move.
///
/// File panel part 3: a selected row fills nn_cyan at alpha 0.14 and shows
/// its number in nn_cyan — the changed row's green bar stays visible
/// whatever the selection. The number cell is clickable: pointer cursor,
/// nn_cyan on hover, and a click selects its line.
fn file_row(ix: usize, panel: &FilePanel, weak: &WeakEntity<ChatView>) -> Div {
    let number = row_number(ix);
    let text = match &panel.content {
        FileContent::Lines(lines) => lines.get(ix).cloned().unwrap_or_default(),
        _ => String::new(),
    };
    let changed = panel.ranges.iter().any(|range| range.contains(&ix));
    let selected =
        panel
            .selected
            .is_some_and(|(begin, end)| ix >= begin.min(end) && ix <= begin.max(end));
    let up = theme::nn_model_up();
    let click_weak = weak.clone();
    div()
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex()
        .flex_row()
        .items_center()
        .font_family(theme::MONO)
        .text_size(px(ROW_FONT_SIZE))
        .when(selected, |row| row.bg(Hsla { a: 0.14, ..theme::nn_cyan() }))
        .when(!selected && changed, |row| row.bg(Hsla { a: 0.10, ..up }))
        .child(
            div()
                .w(px(3.))
                .h_full()
                .flex_shrink_0()
                .when(changed, |bar| bar.bg(up)),
        )
        .child(
            div()
                .id(("file-panel-line-number", ix))
                .w(px(GUTTER_WIDTH))
                .mr(px(12.))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .whitespace_nowrap()
                .cursor_pointer()
                .when(selected, |cell| cell.text_color(theme::nn_cyan()))
                .when(!selected, |cell| cell.text_color(theme::nn_dim_ink()))
                .hover(|cell| cell.text_color(theme::nn_cyan()))
                .on_click({
                    move |event: &ClickEvent, _: &mut Window, cx: &mut App| {
                        let shift = event.modifiers().shift;
                        if let Some(view) = click_weak.upgrade() {
                            view.update(cx, |view, cx| {
                                view.click_line_number(ix, shift, cx);
                            });
                        }
                    }
                })
                .child(number.to_string())
                // Observed like the sidebar rows: the layout tests click a
                // line number to select its line. Transparent in production.
                .test_support(),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .text_color(theme::nn_ink())
                .child(text),
        )
}

/// File panel part 4: the text the header's "Ask" inserts into the
/// text box. `first` and `last` are the selection's line numbers from 1, in
/// either order; `lines` is the file's lines.
///
/// The first line is the reference — `path:40` for one line, `path:40-52`
/// for a range — with the path relative to the session's folder `cwd` when
/// it is inside it. Then, for a selection of up to 10 lines, each selected
/// line with "> " before it; for more than 10, only the first. One empty
/// line closes the text, so the comment is written below.
fn line_reference(path: &str, cwd: &str, first: usize, last: usize, lines: &[String]) -> String {
    // The path relative to the session's folder when it is inside it.
    let path = std::path::Path::new(path);
    let relative = if !cwd.is_empty() {
        path.strip_prefix(cwd).unwrap_or(path)
    } else {
        path
    };
    let relative = relative.to_string_lossy();
    let (first, last) = (first.min(last), first.max(last));

    let mut out = String::new();
    if first == last {
        out.push_str(&format!("{relative}:{first}"));
    } else {
        out.push_str(&format!("{relative}:{first}-{last}"));
    }
    out.push('\n');

    // Up to 10 lines quoted; more than 10, only the first.
    let quoted = if last - first < 10 {
        first..=last
    } else {
        first..=first
    };
    for ix in quoted {
        let text = lines.get(ix - 1).map(String::as_str).unwrap_or("");
        out.push_str("> ");
        out.push_str(text);
        out.push('\n');
    }

    // One empty line, so the comment is written below.
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use super::{changed_lines, line_reference, next_range, panel_width, FileEdit};

    /// File panel part 1: the panel's width — the smaller of 45% of the
    /// room and the room minus the chat's floor ([`theme::CHAT_MIN_WIDTH`]).
    /// Under 360 px the panel takes the whole room and the chat column is
    /// not drawn.
    ///
    /// File panel part 3: a saved preference replaces the 45% share —
    /// clamped to 360..=the room minus the floor; under the floor the panel
    /// takes the whole room whatever the preference says.
    #[test]
    fn panel_width_takes_45_percent_until_the_floor() {
        // 45% of 1600 = 720, under 1600 - 688 = 912: 720.
        assert_eq!(panel_width(1600., None), 720.);
        // 45% of 1100 = 495, over 1100 - 688 = 412: 412.
        assert_eq!(panel_width(1100., None), 412.);
        // 900 - 688 = 212, under 360: the panel takes the whole room.
        assert_eq!(panel_width(900., None), 900.);
        // A preference within 360..=912 stays as it is.
        assert_eq!(panel_width(1600., Some(500.)), 500.);
        // Over the maximum: clamped to 1600 - 688 = 912.
        assert_eq!(panel_width(1600., Some(2000.)), 912.);
        // Under the floor: lifted to 360.
        assert_eq!(panel_width(1600., Some(100.)), 360.);
        // A room of 900: any preference, the panel takes the whole room.
        assert_eq!(panel_width(900., Some(500.)), 900.);
        assert_eq!(panel_width(900., Some(2000.)), 900.);
        assert_eq!(panel_width(900., Some(100.)), 900.);
    }

    /// File panel part 2: `changed_lines` — an edit that keeps its first
    /// and last line and changes only the middle one marks that one line;
    /// an edit whose `new` is not in the text marks none; with `all` and
    /// two places, it marks both.
    #[test]
    fn changed_lines_marks_the_edit_places() {
        // The edit keeps its first line ("one") and its last line
        // ("three") and changes the middle one: the mark is the line
        // "TWO" holds, index 2 from 0.
        let text = "start\none\nTWO\nthree\nend\n";
        let middle = FileEdit {
            old: "one\ntwo\nthree".to_string(),
            new: "one\nTWO\nthree".to_string(),
            all: false,
        };
        assert_eq!(changed_lines(text, &[middle]), vec![2..3]);
        // The edit's `new` is not in the text — a later edit may have
        // replaced it: no mark.
        let missing = FileEdit {
            old: "one\ntwo\nthree".to_string(),
            new: "one\nX\nthree".to_string(),
            all: false,
        };
        assert_eq!(changed_lines(text, &[missing]), Vec::<Range<usize>>::new());
        // With `all` and two places, both hold the mark: the file
        // already holds `new` in both places.
        let twice = "a\nKEEP\nb\nKEEP\nc\n";
        let both = FileEdit {
            old: "keep".to_string(),
            new: "KEEP".to_string(),
            all: true,
        };
        assert_eq!(changed_lines(twice, &[both]), vec![1..2, 3..4]);
    }

    /// File panel part 2: an edit that only removes text marks none —
    /// the cut leaves nothing of `new`, whatever the text holds.
    #[test]
    fn a_removed_edit_marks_none() {
        let text = "alpha\ngamma\n";
        let removed = FileEdit {
            old: "alpha\nbetagamma\n".to_string(),
            new: "alpha\ngamma\n".to_string(),
            all: false,
        };
        assert_eq!(changed_lines(text, &[removed]), Vec::<Range<usize>>::new());
    }

    /// File panel part 3: `next_range` — with no current range, › (delta
    /// ≥ 0) takes the first and ‹ the last; with one, the step wraps.
    #[test]
    fn next_range_takes_the_ends_from_none_and_wraps() {
        // 3 ranges: 0, 1, 2.
        assert_eq!(next_range(None, 3, 1), 0);
        assert_eq!(next_range(None, 3, -1), 2);
        assert_eq!(next_range(Some(2), 3, 1), 0);
        assert_eq!(next_range(Some(0), 3, -1), 2);
    }

    /// File panel part 4: the reference text — one line, a range of 3 lines,
    /// and a range of 11 lines (over ten, only the first line quoted).
    #[test]
    fn line_reference_quotes_up_to_ten_lines() {
        let cwd = "/home/user/project";
        let path = "/home/user/project/src/main.rs";
        let lines: Vec<String> = (1..=50).map(|n| format!("line {n}")).collect();
        // One line: the path relative to the session folder, then the line.
        assert_eq!(
            line_reference(path, cwd, 40, 40, &lines),
            "src/main.rs:40\n> line 40\n\n"
        );
        // A range of 3 lines: all three quoted.
        assert_eq!(
            line_reference(path, cwd, 40, 42, &lines),
            "src/main.rs:40-42\n> line 40\n> line 41\n> line 42\n\n"
        );
        // A range of 11 lines: over ten, only the first quoted.
        assert_eq!(
            line_reference(path, cwd, 40, 50, &lines),
            "src/main.rs:40-50\n> line 40\n\n"
        );
    }
}