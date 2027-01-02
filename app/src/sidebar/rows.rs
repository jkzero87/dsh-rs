//! The sidebar's row pieces: the running row's live data, the row tooltip and its helpers, the title clamp and the three row kinds' children.
use super::*;

/// The live data a running sidebar row reads (sidebar task step 2): the task
/// list's step count, current item, the turn's elapsed time and, correction
/// 1b, the row's own time-left estimate.
pub(super) struct RunningLive {
    /// "STEP 3/4" / "TASK 2/4" / "DONE 4/4" from [`step_count`], or `None`
    /// with no task list.
    pub(super) step_text: Option<String>,
    pub(super) current: Option<String>,
    pub(super) elapsed: Option<String>,
    /// Rustia redesign 2 (Juan 2026-12-24): `StepCount::progress` as f32 —
    /// the same fraction the title bar's steps use — or `None` with no task
    /// list, which is also when the running card's progress bar hides.
    pub(super) progress: Option<f32>,
    /// Correction 1b: the session's own estimate text ("20–40m left"), or
    /// `None` when the rule says show nothing.
    pub(super) eta: Option<String>,
}

/// The hover tooltip of a sidebar row (sidebar task step 2, dock-polish
/// task STEP 3): the full label without its prefix as the title, the full
/// path with "~" for $HOME, the turn/worked/finished line and the change
/// report. Every text carries its colour explicitly —
/// [`row_tooltip_lines`] is the single source, and the contrast test in
/// layout_test.rs walks it, so no tooltip text can lose its colour.
#[derive(Clone)]
pub(crate) struct RowTooltip {
    /// The row the tooltip belongs to: the hover state matches on it, and
    /// the placement reads its bounds from it.
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) path: String,
    pub(crate) turns: u64,
    /// The session's worked time in milliseconds; [`worked_label`] shapes
    /// it, and zero worked time leaves the stat line without that part.
    pub(crate) worked_ms: u64,
    /// The row's clock label ("17:47"), computed with the row.
    pub(crate) clock: String,
    pub(crate) files_changed: Option<u64>,
    pub(crate) added: Option<u64>,
    pub(crate) removed: Option<u64>,
}

/// The path with "~" standing in for $HOME (dock-polish task STEP 3).
pub(crate) fn home_tilde(path: &str) -> String {
    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim_end_matches('/');
        if !home.is_empty() {
            if path == home {
                return "~".to_string();
            }
            if let Some(rest) = path.strip_prefix(&format!("{home}/")) {
                return format!("~/{rest}");
            }
        }
    }
    path.to_string()
}

/// Dock-polish task STEP 3: the row tooltip's text as it draws — lines of
/// `(text, explicit colour)` spans. Line 1 is the title, the label without
/// its short prefix: pale pink, weight 700, 16 px, up to 3 lines (the
/// card clamps it). Then three 14 px lines: the path with "~" for $HOME;
/// "1 turn · 36m · finished 17:47" — turns, worked time and the row's
/// clock; and "19 files · +2328 −662" with the changes card's green and
/// red.
pub(crate) fn row_tooltip_lines(data: &RowTooltip) -> Vec<Vec<(String, Hsla)>> {
    let mut lines = Vec::new();
    // The title: the label without its prefix.
    let (_prefix, title) = split_label_prefix(&data.label);
    lines.push(vec![(title, theme::nn_new_session_text())]);
    // The path, with "~" for the home directory.
    lines.push(vec![(home_tilde(&data.path), theme::nn_dim_ink())]);
    // Turns, worked time and the finish clock.
    let mut stats = if data.turns == 1 {
        vec!["1 turn".to_string()]
    } else {
        vec![format!("{} turns", data.turns)]
    };
    if let Some(worked) = worked_label(data.worked_ms) {
        stats.push(worked);
    }
    stats.push(format!("finished {}", data.clock));
    lines.push(vec![(stats.join(" · "), theme::nn_dim_ink())]);
    // The change report, in the changes card's green and red.
    if let Some(files) = data.files_changed {
        let mut spans = vec![(format!("{files} files · "), theme::nn_dim_ink())];
        if let Some(added) = data.added {
            spans.push((format!("+{added} "), theme::nn_diff_add_fg()));
        }
        if let Some(removed) = data.removed {
            spans.push((format!("−{removed}"), theme::nn_diff_del_fg()));
        }
        lines.push(spans);
    }
    lines
}

/// Dock-polish task STEP 3: the row tooltip's card — the window's font
/// family set on the card itself (the rows' tooltip text was rendering in
/// the system font), a solid card background, a 1 px cyan-tinted border,
/// radius 6 and 12 px of padding. The title is pale pink, weight 700, 16 px,
/// up to 3 lines; the detail lines are 14 px.
pub(crate) fn row_tooltip_card(data: &RowTooltip) -> Div {
    let mut card = div()
        .max_w(px(420.))
        .flex()
        .flex_col()
        .gap_1()
        .p(px(12.))
        .bg(theme::nn_card_solid())
        .border_1()
        .border_color(theme::nn_tooltip_border())
        .rounded(px(6.))
        .font_family(theme::DOSSIS_FAMILY);
    for (index, line) in row_tooltip_lines(data).into_iter().enumerate() {
        let spans = line.into_iter().map(|(text, color)| {
            let span = div().text_color(color);
            if index == 0 {
                span
                    .text_size(px(16.))
                    .font_weight(FontWeight::BOLD)
                    .line_clamp(3)
                    .child(text)
            } else {
                span.text_size(px(14.)).child(text)
            }
        });
        card = card.children(spans);
    }
    card
}

/// A muted span for the row's info line (sidebar task step 2).
pub(super) fn row_muted(text: impl IntoElement) -> AnyElement {
    div()
        .text_color(theme::nn_dim_ink())
        .child(text)
        .into_any_element()
}

/// The status mark of a finished session (sidebar task step 2): the glyph,
/// its colour, and the word that replaces the worked time. `completed` keeps
/// the worked time, so its word is `None`. The glyphs come from the same set
/// as the transcript markers (✓ ✗ ▶ ⋯ ○) plus the amber square.
pub(crate) fn end_mark(last_end: &str) -> (&'static str, Hsla, Option<&'static str>) {
    match last_end {
        "completed" => ("✓", theme::nn_cyan().alpha(0.7), None),
        "aborted" => ("■", theme::nn_amber(), Some("stopped")),
        "error" => ("✗", theme::nn_diff_del_fg(), Some("failed")),
        "max-tokens" | "step-limit" => ("⋯", theme::nn_amber(), Some("cut")),
        "open" => ("○", theme::nn_amber(), Some("interrupted")),
        _ => ("○", theme::nn_dim_ink(), None),
    }
}

/// The folder label for a sidebar row (sidebar task step 2): the cwd's last
/// path component, or "home" when the cwd is the user's home directory.
pub(crate) fn folder_display(cwd: &str) -> String {
    if !cwd.is_empty() {
        if let Ok(home) = std::env::var("HOME") {
            if std::path::Path::new(cwd)
                == std::path::Path::new(home.trim_end_matches('/'))
            {
                return "home".to_string();
            }
        }
    }
    folder_name(cwd)
}

/// Capitalise the title's first letter (status strip task STEP 4): the part
/// of the label after a short prefix starts the title with a capital.
fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The short-prefix split of a row label (status strip task STEP 4). A label
/// like "Window: useful sidebar rows" carries the session's kind as a short
/// prefix: the text before the first ": " is at most 16 characters, has no
/// spaces and does not start with "/" (a path is never a prefix). When the
/// label carries one, it comes back lower-cased first in the details line
/// ("window · dsh-rs · 40m · +3060 −345") and the title keeps the part after
/// the prefix, capitalised ("Useful sidebar rows"). Display only: the row's
/// data keeps the full label. Without a prefix the label is the title as it
/// stands.
pub(crate) fn split_label_prefix(label: &str) -> (Option<String>, String) {
    let Some((prefix, rest)) = label.split_once(": ") else {
        return (None, label.to_string());
    };
    if prefix.is_empty()
        || prefix.chars().count() > 16
        || prefix.contains(' ')
        || prefix.starts_with('/')
        || rest.is_empty()
    {
        return (None, label.to_string());
    }
    (
        Some(prefix.to_lowercase()),
        capitalize_first(rest),
    )
}

/// The sidebar title column's width offset from the sidebar width (the
/// sidebar cut task, Juan 2026-12-29): the list wrapper's 8 px each side
/// (16), the card's 1 px border and 12 px padding each side (26), the
/// 14 px status mark and the 8 px gap between mark and title column (22).
/// The title column — and so the title's line — is `sidebar_width - 64`
/// wide.
pub(crate) const SIDEBAR_TITLE_COLUMN_OFFSET: f32 = 64.;

/// The sidebar title's clamp (the sidebar cut task, Juan 2026-12-29): the
/// title takes at most two lines and breaks between words; when the whole
/// title does not fit the two lines, it ends with "…". A word wider than
/// the line is broken between characters — gpui's wrap_line breaks it at
/// a grapheme boundary when no word boundary fits — so the title still
/// uses its two lines; a word that fits in a line is never split.
/// `line_width` is the title column's width and `measure` gives one
/// character's width in the title's font at the title's size. The walk
/// sums character advances, which never under-estimates the shaped width,
/// so a clamped title always fits the two lines it is given.
pub(crate) fn clamp_title(title: &str, line_width: f32, measure: impl Fn(char) -> f32) -> String {
    // The words with their widths and the width of the whitespace before
    // each (the separator from the previous word).
    struct Word<'a> {
        text: &'a str,
        width: f32,
        sep: f32,
    }
    let mut words: Vec<Word> = Vec::new();
    let mut start: Option<usize> = None;
    let mut width = 0.;
    let mut sep = 0.;
    for (ix, ch) in title.char_indices() {
        if ch.is_whitespace() {
            if let Some(s) = start.take() {
                words.push(Word {
                    text: &title[s..ix],
                    width,
                    sep,
                });
                width = 0.;
                sep = 0.;
            }
            sep += measure(ch);
        } else {
            if start.is_none() {
                start = Some(ix);
            }
            width += measure(ch);
        }
    }
    if let Some(s) = start {
        words.push(Word {
            text: &title[s..],
            width,
            sep,
        });
    }
    // The segments gpui's wrap_line breaks the title into. Its break
    // positions come from icu_segmenter's UAX #14 line segmenter, which
    // allows a break not only at a space but also after characters such as
    // "/" and "-": "tools/think_measure.py" is one space-word yet two
    // segments ("tools/" and "think_measure.py"). A break is not allowed
    // before "/" or "." (UAX #14 forbids a break before those), so the
    // space in "Review /home" and in "file): ..." stays glued to what
    // follows. The count walk below runs over these segments, so a title
    // gpui breaks inside a space-word is counted the way it is drawn.
    let mut segs: Vec<Word> = Vec::new();
    let chars: Vec<(usize, char)> = title.char_indices().collect();
    let mut seg_start = 0usize;
    let mut seg_width = 0.;
    for (i, &(ix, ch)) in chars.iter().enumerate() {
        seg_width += measure(ch);
        if i + 1 == chars.len() {
            break;
        }
        let next = chars[i + 1].1;
        let brk = match ch {
            '/' | '-' => true,
            ' ' => next != '/' && next != '.',
            _ => false,
        };
        if brk {
            let end = ix + ch.len_utf8();
            segs.push(Word {
                text: &title[seg_start..end],
                width: seg_width,
                sep: 0.,
            });
            seg_start = end;
            seg_width = 0.;
        }
    }
    if seg_start < title.len() {
        segs.push(Word {
            text: &title[seg_start..],
            width: seg_width,
            sep: 0.,
        });
    }
    // Does the whole title fit the two lines? The walk mirrors gpui's
    // wrap_line over the segments: a segment wider than the line starts a
    // fresh line — gpui keeps the segments before it at a break — and is
    // broken between characters, each piece carrying at most line_width.
    let mut lines = 1usize;
    let mut used = 0.;
    for word in segs.iter() {
        if word.width > line_width {
            if used > 0. {
                lines += 1;
            }
            let mut w = 0.;
            for ch in word.text.chars() {
                let cw = measure(ch);
                if w > 0. && w + cw > line_width {
                    lines += 1;
                    w = cw;
                } else {
                    w += cw;
                }
            }
            used = w;
        } else {
            let need = if used == 0. { word.width } else { word.sep + word.width };
            if used + need <= line_width {
                used += need;
            } else {
                lines += 1;
                used = word.width;
            }
        }
    }
    if lines <= 2 {
        return title.to_string();
    }
    // The cut. Line 1: the whole words that fit — the same greedy walk.
    let mut first = 0usize;
    let mut used = 0.;
    while first < words.len() {
        let word = &words[first];
        let need = if first == 0 { word.width } else { word.sep + word.width };
        if used + need > line_width {
            break;
        }
        used += need;
        first += 1;
    }
    let ellipsis_w = measure('…');
    let budget = line_width - ellipsis_w;
    let mut out = String::new();
    if first == 0 {
        // The first word is wider than the line: gpui breaks it between
        // characters — line 1 keeps its longest character prefix, line 2
        // the continuation up to the ellipsis, and the words after it
        // while they fit. The pieces of the broken word join without a
        // space.
        let mut w = 0.;
        let mut w2 = 0.;
        let mut broken = false;
        let mut word_ended = true;
        for ch in words[0].text.chars() {
            let cw = measure(ch);
            if !broken {
                if w == 0. || w + cw <= line_width {
                    out.push(ch);
                    w += cw;
                    continue;
                }
                broken = true;
            }
            if w2 + cw <= budget {
                out.push(ch);
                w2 += cw;
            } else {
                word_ended = false;
                break;
            }
        }
        if word_ended {
            // The word ended on line 2: the words after it can join.
            for word in words[1..].iter() {
                if word.width > line_width {
                    break;
                }
                let need = word.sep + word.width;
                if w2 + need > budget {
                    break;
                }
                out.push(' ');
                out.push_str(word.text);
                w2 += need;
            }
        }
        out.push('…');
        return out;
    }
    for (k, word) in words[..first].iter().enumerate() {
        if k > 0 {
            out.push(' ');
        }
        out.push_str(word.text);
    }
    // Line 2: the whole words that fit with the ellipsis; when not even
    // one does, line 2 goes and the ellipsis follows line 1's last word.
    // A word wider than the line that opens line 2 is broken between
    // characters: its characters fill line 2 up to the ellipsis.
    let mut second = String::new();
    let mut used = 0.;
    if first < words.len() && words[first].width > line_width {
        for ch in words[first].text.chars() {
            let cw = measure(ch);
            if used + cw > budget {
                break;
            }
            second.push(ch);
            used += cw;
        }
    } else {
        let mut ix = first;
        while ix < words.len() {
            let word = &words[ix];
            let need = if second.is_empty() { word.width } else { word.sep + word.width };
            if used + need > budget {
                break;
            }
            if !second.is_empty() {
                second.push(' ');
            }
            second.push_str(word.text);
            used += need;
            ix += 1;
        }
    }
    if !second.is_empty() {
        out.push(' ');
        out.push_str(&second);
    }
    out.push('…');
    out
}

/// The task row's children (sidebar task step 2, status strip task STEP 4):
/// the status mark beside a column with the title and the details line under
/// it — the details start under the title text, not under the status mark.
/// The title is the New session button's pale pink at weight 700 and the
/// body size, active and inactive rows alike. A label's short prefix ("Window"
/// of "Window: useful sidebar rows") leads the details line lower-cased, and
/// the title keeps the rest, capitalised. The muted details carry the folder
/// · worked · ±lines line with the clock time at the right edge; a waiting
/// session says "WAITING FOR YOU" in amber in place of the worked time; any
/// status but `completed` writes its word ("stopped", "failed", "cut",
/// "interrupted") in place of the worked time. Added lines in green, removed
/// in red, both softened. Parts with no value are left out.
pub(super) fn task_row_children(
    row: &SessionRow,
    clock: &str,
    folder: &str,
    title_color: Hsla,
    title_line_width: f32,
    title_measure: &dyn Fn(char) -> f32,
) -> Vec<AnyElement> {
    let (prefix, title) = split_label_prefix(&row.label);
    // The sidebar cut task: the title's two-line clamp — at most two
    // lines, breaks between words, "…" after a whole word when it does
    // not fit.
    let title = clamp_title(&title, title_line_width, title_measure);
    let (mark, mark_color, end_word) = if row.waiting_approval {
        ("○", theme::nn_amber(), Some("WAITING FOR YOU"))
    } else {
        end_mark(&row.last_end)
    };
    let title_el = div()
        // The layout test (sidebar cut task) finds the drawn title with
        // window.find to check its lines stay inside the card.
        .id(format!("session-title-{}", row.id))
        .flex_1()
        .min_w_0()
        .text_size(theme::TEXT_BODY)
        .font_weight(FontWeight::BOLD)
        // Neon over darkness point 3 (Juan 2026-12-24): the title's
        // colour reads the state — #D8BCC9 on the normal card, the lit
        // #FFD6E8 on the open, running and waiting ones.
        .text_color(title_color)
        .line_clamp(2)
        .child(title)
        // Observed like the row: the layout test finds the drawn title by
        // id and checks its lines stay inside the card.
        .test_support();
    // The info line: prefix · folder · worked (or the status word) ·
    // ±lines, then the clock time at the right edge.
    let mut parts: Vec<AnyElement> = Vec::new();
    if let Some(prefix) = &prefix {
        parts.push(row_muted(prefix.clone()));
        parts.push(row_muted(" · "));
    }
    parts.push(row_muted(folder.to_string()));
    if let Some(word) = end_word {
        parts.push(row_muted(" · "));
        parts.push(
            div()
                .text_color(mark_color)
                .child(word)
                .into_any_element(),
        );
    } else if let Some(worked) = worked_label(row.worked_ms) {
        parts.push(row_muted(" · "));
        parts.push(row_muted(worked));
    }
    let has_add = row.added.is_some_and(|a| a > 0);
    let has_del = row.removed.is_some_and(|r| r > 0);
    if has_add || has_del {
        parts.push(row_muted(" · "));
        // Rustia redesign 2 (Juan 2026-12-24): the 13 px texts inside the
        // cards become 15 px.
        let mut diff = div().flex().flex_row().gap_1().text_size(px(15.));
        if has_add {
            diff = diff.child(
                div()
                    .text_color(theme::nn_diff_add_fg().alpha(0.8))
                    .child(format!("+{}", row.added.unwrap_or(0))),
            );
        }
        if has_del {
            diff = diff.child(
                div()
                    .text_color(theme::nn_diff_del_fg().alpha(0.8))
                    .child(format!("−{}", row.removed.unwrap_or(0))),
            );
        }
        parts.push(diff.into_any_element());
    }
    let info_line = div()
        .flex()
        .flex_row()
        .items_center()
        .min_w_0()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w_0()
                .text_size(px(15.))
                .whitespace_nowrap()
                .overflow_hidden()
                .children(parts),
        )
        .child(
            div()
                .text_color(theme::nn_dim_ink())
                .text_size(px(15.))
                .whitespace_nowrap()
                .child(clock.to_string()),
        );
    // The mark and the title/details column share one row, so the details
    // line starts under the title text instead of under the mark.
    vec![
        div()
            .flex()
            .flex_row()
            .items_start()
            .gap_2()
            .child(div().text_color(mark_color).child(marker_box(mark)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(title_el)
                    .child(info_line),
            )
            .into_any_element(),
    ]
}

/// The running row's children (status strip task STEP 4): the mark and a
/// column with the title, the status line and the current task item. The
/// title carries the same pale pink 700 styling as every task title (Neon
/// over darkness point 3, Juan 2026-12-24: the running card keeps the lit
/// #FFD6E8 — the colour comes in as `title_color`). While the turn runs the
/// status line reads "RUNNING {step_text} · {elapsed} · {eta}" (cyan) — the
/// step text is the count of the live task list ("STEP 3/4", or "TASK 3/4"
/// when the list carries no numbered steps), the elapsed time the turn's
/// clock, and the time left ("20–40m left") the row's own session's estimate
/// (correction 1b). The 2026-12-26 status line task: the running line
/// leaves the label's prefix out — the title right above it carries it — so
/// the clock at the right edge keeps its room; the text is cut with an
/// ellipsis when it still does not fit, with 8 px between it and the clock,
/// and the clock never shrinks. A row waiting for approval reads "WAITING
/// FOR YOU" (amber) instead — the turn is stopped on the approval, not
/// running — and keeps its prefix: the prefix is the status line's own.
/// Under it, the current task item (`data.current_content` from
/// [`crate::step_count`]) in one muted line. All lines are 15 px (Rustia
/// redesign 2); the clock stays at the status line's right edge. Both update
/// live: the footer tick re-renders every second while a turn runs. The
/// probe carries the status text's and the clock's boxes ("status-text-{id}",
/// "status-clock-{id}") so the layout test can measure the room between
/// them.
pub(super) fn running_row_children(
    row: &SessionRow,
    live: Option<&RunningLive>,
    clock: &str,
    title_color: Hsla,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    title_line_width: f32,
    title_measure: &dyn Fn(char) -> f32,
) -> Vec<AnyElement> {
    let (prefix, title) = split_label_prefix(&row.label);
    // The sidebar cut task: the title's two-line clamp — the same as the
    // task row's title.
    let title = clamp_title(&title, title_line_width, title_measure);
    let title_el = div()
        .flex_1()
        .min_w_0()
        .text_size(theme::TEXT_BODY)
        .font_weight(FontWeight::BOLD)
        .text_color(title_color)
        .line_clamp(2)
        .child(title);
    // The status line: RUNNING (no prefix — the title above carries it)
    // with the step text and the elapsed time, or "WAITING FOR YOU" in
    // amber with the label's prefix.
    let (status_text, status_color) = if row.waiting_approval {
        (
            prefix
                .map(|p| format!("{p} · WAITING FOR YOU"))
                .unwrap_or_else(|| "WAITING FOR YOU".to_string()),
            theme::nn_amber(),
        )
    } else {
        // The 2026-12-26 status line task: the running line leaves the
        // prefix out so the clock keeps its room.
        let mut text = "RUNNING".to_string();
        if let Some(live) = live {
            // STEP 1 of the status strip task: the step count leads with
            // the current position ("RUNNING STEP 3/4"), the same pure count
            // as the composer's task line.
            if let Some(step_text) = &live.step_text {
                text.push_str(&format!(" {step_text}"));
            }
            if let Some(elapsed) = &live.elapsed {
                text.push_str(&format!(" · {elapsed}"));
            }
            // Correction 1b: the row's own time left, the strip's text.
            if let Some(eta) = &live.eta {
                text.push_str(&format!(" · {eta}"));
            }
        }
        (text, theme::nn_cyan())
    };
    // The 2026-12-26 status line task: 8 px of gap between the text and
    // the clock, the text cut with an ellipsis when it still does not fit,
    // and the clock never shrinks. The probe carries both boxes so the
    // layout test measures the room between them.
    let status_text_el = div()
        .flex_1()
        .min_w_0()
        // Rustia redesign 2 (Juan 2026-12-24): 15 px like the rest
        // of the card's texts.
        .text_size(px(15.))
        .text_color(status_color)
        .whitespace_nowrap()
        .overflow_hidden()
        .text_ellipsis()
        .on_prepaint({
            let probe = probe.clone();
            let key = format!("status-text-{}", row.id);
            move |bounds, _, _| {
                probe.borrow_mut().insert(key.clone(), bounds);
            }
        })
        .child(status_text);
    let status_line = div()
        .flex()
        .flex_row()
        .items_center()
        .min_w_0()
        .gap_2()
        .child(status_text_el)
        .child(
            div()
                .flex_shrink_0()
                .text_color(theme::nn_dim_ink())
                .text_size(px(15.))
                .whitespace_nowrap()
                .on_prepaint({
                    let probe = probe.clone();
                    let key = format!("status-clock-{}", row.id);
                    move |bounds, _, _| {
                        probe.borrow_mut().insert(key.clone(), bounds);
                    }
                })
                .child(clock.to_string()),
        );
    let mut children: Vec<AnyElement> = vec![
        div()
            .flex()
            .flex_row()
            .items_start()
            .gap_2()
            .child(
                div()
                    .text_color(theme::nn_cyan())
                    .child(marker_box("▶")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(title_el)
                    .child(status_line),
            )
            .into_any_element(),
    ];
    // The current task item under the status line, in one muted line.
    if let Some(current) = live.and_then(|live| live.current.clone()) {
        children.push(
            div()
                .text_size(px(15.))
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(current)
                .into_any_element(),
        );
    }
    children
}

/// The quick chat row's children (sidebar task step 2): one muted line, the
/// label with an ellipsis, and the clock time at the right edge. No folder,
/// no mark.
pub(super) fn quick_row_children(row: &SessionRow, clock: &str) -> Vec<AnyElement> {
    let line = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .text_ellipsis()
                .child(row.label.clone()),
        )
        .child(
            div()
                .text_sm()
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .child(clock.to_string()),
        );
    vec![line.into_any_element()]
}
