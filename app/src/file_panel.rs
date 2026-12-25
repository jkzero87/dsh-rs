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
//! Not in this part: marking changes, refreshing a file that changes,
//! dragging the panel's width, comments, syntax colours, horizontal scroll.

use std::ops::Range;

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
const MIN_PANEL_WIDTH: f32 = 360.;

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
}

/// The panel's width at a room of `room` px — the window width minus the
/// sidebar (0 when it is hidden): the smaller of 45% of the room and the
/// room minus [`theme::CHAT_MIN_WIDTH`]. Under 360 px the panel takes the
/// whole room and the chat column is not drawn, so the width is the room
/// itself.
pub(crate) fn panel_width(room: f32) -> f32 {
    let width = (room * ROOM_FRACTION).min(room - theme::CHAT_MIN_WIDTH);
    if width < MIN_PANEL_WIDTH {
        room
    } else {
        width
    }
}

/// Read `path` for the panel: the lines with each tab as 4 spaces, or the
/// one message the panel shows. The size is checked before reading; a NUL
/// byte or invalid UTF-8 is not a text file.
fn read_file_lines(path: &str) -> Result<Vec<String>, String> {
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
    Ok(text
        .lines()
        .map(|line| line.replace('\t', "    "))
        .collect())
}

impl ChatView {
    /// File panel part 1: open `path` at `line` (from 1) beside the chat.
    /// The panel goes to Loading and the read runs on the background
    /// executor; when the answer arrives it is dropped if the panel is
    /// closed or shows another path, and otherwise the lines land with the
    /// first line scrolled to the top. A click on the file already open
    /// reads it again.
    pub(crate) fn open_file(&mut self, path: String, line: usize, cx: &mut Context<Self>) {
        self.file_panel = Some(FilePanel {
            path: path.clone(),
            line,
            content: FileContent::Loading,
            scroll: UniformListScrollHandle::new(),
            needs_focus: true,
        });
        cx.notify();
        let path_for_read = path.clone();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move { read_file_lines(&path_for_read) })
                .await;
            let _ = this.update(cx, |view, cx| {
                // Drop the answer when the panel is closed or shows another
                // path; the panel may have moved on while the read ran.
                let Some(panel) = view.file_panel.as_mut() else {
                    return;
                };
                if panel.path != path {
                    return;
                }
                panel.content = match result {
                    Ok(lines) => FileContent::Lines(lines),
                    Err(message) => FileContent::Message(message),
                };
                if matches!(panel.content, FileContent::Lines(_)) {
                    // The opened line goes to the top of the list.
                    panel
                        .scroll
                        .scroll_to_item_strict(panel.line.saturating_sub(1), ScrollStrategy::Top);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The panel element: header over body, at `width` px, `None` when the
    /// panel is closed. The caller places it in `body`, after the chat
    /// column, and keeps it out while the settings panel is open.
    pub(crate) fn file_panel_element(&self, weak: &WeakEntity<ChatView>, width: f32) -> Option<Div> {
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
            // The file name, bold nn_ink.
            .child(
                div()
                    .flex_shrink_0()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::nn_ink())
                    .whitespace_nowrap()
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
            // The number of lines, once the read answered.
            .when_some(line_count, |header, count| {
                header.child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_color(theme::nn_dim_ink())
                        .child(format!("{count} lines")),
                )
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
                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.file_panel = None;
                                    cx.notify();
                                });
                            }
                        }
                    })
                    .child("✕"),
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
                            range.map(|ix| file_row(ix, panel)).collect::<Vec<_>>()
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
                .child(header)
                .child(body),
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
fn file_row(ix: usize, panel: &FilePanel) -> Div {
    let number = row_number(ix);
    let text = match &panel.content {
        FileContent::Lines(lines) => lines.get(ix).cloned().unwrap_or_default(),
        _ => String::new(),
    };
    div()
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex()
        .flex_row()
        .items_center()
        .font_family(theme::MONO)
        .text_size(px(ROW_FONT_SIZE))
        .child(
            div()
                .w(px(GUTTER_WIDTH))
                .mr(px(12.))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .whitespace_nowrap()
                .text_color(theme::nn_dim_ink())
                .child(number.to_string()),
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

#[cfg(test)]
mod tests {
    use super::panel_width;

    /// File panel part 1: the panel's width — the smaller of 45% of the
    /// room and the room minus the chat's floor ([`theme::CHAT_MIN_WIDTH`]).
    /// Under 360 px the panel takes the whole room and the chat column is
    /// not drawn.
    #[test]
    fn panel_width_takes_45_percent_until_the_floor() {
        // 45% of 1600 = 720, under 1600 - 688 = 912: 720.
        assert_eq!(panel_width(1600.), 720.);
        // 45% of 1100 = 495, over 1100 - 688 = 412: 412.
        assert_eq!(panel_width(1100.), 412.);
        // 900 - 688 = 212, under 360: the panel takes the whole room.
        assert_eq!(panel_width(900.), 900.);
    }
}