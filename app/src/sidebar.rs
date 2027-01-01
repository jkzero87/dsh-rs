use super::*;

mod groups;
pub(crate) use groups::{SIDEBAR_LIST_OVERDRAW, SidebarGroup, SidebarItem, sidebar_group};
use groups::{RowHeightKey, RowKind, group_header, hits_header};

mod rows;
// The close card (Juan 2026-12-31) reads a task's title from its row's
// label, so the prefix split stands outside the test gate too.
pub(crate) use rows::{RowTooltip, folder_display, row_tooltip_card, split_label_prefix};
#[cfg(test)]
pub(crate) use rows::{clamp_title, end_mark, home_tilde, row_tooltip_lines};
use rows::{
    SIDEBAR_TITLE_COLUMN_OFFSET, RunningLive, quick_row_children, row_muted,
    running_row_children, task_row_children,
};

impl ChatView {

    pub(crate) fn sidebar_block(&mut self, window: &Window, cx: &mut Context<Self>, weak: WeakEntity<ChatView>, probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>, sidebar_width: f32) -> Option<AnyElement> {
        // The sidebar (design task step 4, sidebar task step 2): a column
        // with the brand logo, the new-session button and the session rows,
        // grouped under labels by the local date of the last update. The rows
        // container scrolls on its own; the layout test guards it inside the
        // window. Rustia redesign 2 (Juan 2026-12-24): every row — the task
        // rows, the quick chats too — is a card (radius 10, a 1 px edge,
        // 12 px by 10 px of padding), the open session and the running one
        // carry the lit colours, the card waiting for approval wears the
        // amber edge, and the running one adds a progress bar at its bottom.
        // Three row kinds (sidebar task step 2): a task row (change reports,
        // 2 minutes or more of worked time, running or waiting) shows the
        // engine's label under a status mark, over a muted folder · worked ·
        // ±lines line with the clock time at the right edge; a running row
        // adds "RUNNING n/m · elapsed · time left" (correction 1b: the time
        // left is that row's own session's estimate) and the current task
        // item; everything else is a quick chat — one muted line with the
        // label and the clock time. Hovering any row shows a tooltip with
        // the full label, path, turns and files changed; the hover only
        // tracks while the pointer is inside the window (the tooltip bug,
        // below).
        let sidebar = self.sidebar.then(|| {
            // Design task step 4: group the rows by the local date of the
            // last update. The server sends them newest-first, so a group's
            // header is emitted the first time its group shows up.
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let tz_offset = local_utc_offset_secs();
            let today = local_day_number(now_ms, tz_offset);
            // Correction 1b: the time-left estimate of every running row,
            // computed before the row loop — the loop borrows `self.rows`
            // and the estimate needs `&mut self` (it writes the session's
            // freeze). The strip reads the active session's; the freeze
            // lives per session now.
            let mut etas: HashMap<String, Option<String>> = HashMap::new();
            let running_ids: Vec<String> = self
                .rows
                .iter()
                .filter(|row| row.running)
                .map(|row| row.id.clone())
                .collect();
            for id in running_ids {
                let eta = self.session_eta_text(&id);
                etas.insert(id, eta);
            }
            // The 2026-12-26 task: the rows are a virtualized list —
            // gpui's `list` builds only the visible rows (plus a little
            // overdraw), so a frame pays for a dozen cards, not for every
            // session in the list. The item model — the group labels and
            // the rows, in today's order — drives the ListState.
            let items = self.build_sidebar_items(tz_offset, today);
            self.sync_sidebar_list(&items);
            // The 2026-12-26 task: a sidebar width change remeasures the
            // list — the rows' heights depend on the width (a task row's
            // title wraps) and the scroll position stays proportional.
            // The sentinel (-1) makes the first frame "change" the
            // width, like the transcript's reading width.
            if (sidebar_width - self.rendered_sidebar_width).abs() > 0.5 {
                self.rendered_sidebar_width = sidebar_width;
                self.sidebar_list_state.remeasure();
            }
            // The list element: one item per model entry, built only
            // while visible. The render closure reads the view through
            // the weak handle — it runs after this frame's borrow of
            // `self` is over, like the row menus. The wrapper carries
            // the 8 px of side padding and the 10 px of spacing the flex
            // column's gap used to carry: gpui's list lays rows out at
            // the full width and offsets only vertically, so the
            // horizontal part rides on every row.
            let item_count = self.sidebar_items.len();
            let weak_row = weak.clone();
            let probe_row = probe.clone();
            let etas = Rc::new(RefCell::new(etas));
            // The sidebar cut task (Juan 2026-12-29): the title column's
            // width — the sidebar width less the list wrapper's 8 px each
            // side, the card's 1 px border and 12 px padding each side, the
            // 14 px status mark and the 8 px gap between mark and title
            // column. The title's measure: the window's default family at
            // the body size and the title's weight, one character at a
            // time — the font the rows render with. [`clamp_title`] walks
            // the title with it.
            let title_line_width = sidebar_width - SIDEBAR_TITLE_COLUMN_OFFSET;
            // The text system by reference-count: the list's render
            // closure is 'static, so it cannot borrow the window's.
            let ts = window.text_system().clone();
            let mut title_font = font(theme::DOSSIS_FAMILY);
            title_font.weight = FontWeight::BOLD;
            let title_font_id = ts.resolve_font(&title_font);
            // `move`: the closure outlives this frame — it rides into the
            // list's render closure, which is 'static.
            let title_measure = move |ch: char| -> f32 {
                ts.advance(title_font_id, theme::TEXT_BODY, ch)
                    .map(|size| f32::from(size.width))
                    .unwrap_or(0.)
            };
            let rows_list = list(
                self.sidebar_list_state.clone(),
                move |index: usize, window: &mut Window, cx: &mut App| {
                    let Some(view) = weak_row.upgrade() else {
                        return div().into_any_element();
                    };
                    view.read_with(cx, |view, _cx| {
                        let pointer_in = pointer_inside(window);
                        let content = match view.sidebar_items.get(index) {
                            Some(SidebarItem::Group(group)) => group_header(*group),
                            Some(SidebarItem::Row { ix, .. }) => {
                                let Some(row) = view.rows.get(*ix) else {
                                    return div().into_any_element();
                                };
                                let live = view.sidebar_live(row, &etas);
                                let clock = clock_label(row.updated, tz_offset, today);
                                view.sidebar_row_element(
                                    row,
                                    live,
                                    pointer_in,
                                    &probe_row,
                                    &weak_row,
                                    &clock,
                                    title_line_width,
                                    &title_measure,
                                )
                            }
                            Some(SidebarItem::HitsHeader) => hits_header(),
                            Some(SidebarItem::Hit { id }) => {
                                let Some(hit) =
                                    view.search_hits.iter().find(|h| &h.session_id == id)
                                else {
                                    return div().into_any_element();
                                };
                                view.sidebar_hit_element(hit, &weak_row)
                            }
                            Some(SidebarItem::ArchivedToggle) => {
                                view.sidebar_archived_toggle(&weak_row)
                            }
                            None => div().into_any_element(),
                        };
                        // The last row keeps the list's bottom edge, like
                        // the flex column's gap left the last child.
                        div()
                            .w_full()
                            .px(px(8.))
                            .when(index + 1 < item_count, |this| this.pb(px(10.)))
                            .child(content)
                            .into_any_element()
                    })
                },
            )
            .size_full()
            .min_h_0();
            // Piece 10 step 5: the frosted sidebar of skin.css — the
            // pre-blurred wallpaper under a `#040E14C7` wash, and the neon
            // edge where the skin draws a cyan→magenta border-image. The
            // photo is loaded from the theme dir; a missing file falls back
            // to the wash alone (the layout test covers that).
            let sidebar_photo = self.theme_dir.join("wallpaper-blur.jpg");
            // Big centred flames (Juan 2026-12-24): the glass neon sign's
            // size follows the sidebar — width = sidebar_width - 16 (the
            // same 8 px each side as the New session button), height =
            // width * 70 / 342 (the sign's own proportions) — so it grows
            // and shrinks while the sidebar is dragged.
            let logo_w = sidebar_width - 16.;
            let logo_h = logo_w * 70. / 342.;
            div()
                // Sidebar task step 3: the width Juan drags (240..=480,
                // default 300), resolved from the saved preference.
                .w(px(sidebar_width))
                .flex()
                .flex_col()
                .min_h_0()
                .flex_shrink_0()
                // The window-sized photo inside is clipped to the sidebar
                // (Juan 2026-12-19); GPUI clips rectangularly, so the wash
                // and the edge keep their own corners.
                .overflow_hidden()
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("sidebar".into(), bounds);
                    }
                })
                // The frosted layer: behind the content, full size. The
                // photo and the wash are both absolute, so the wash covers
                // the photo instead of being laid out below it and clipped
                // away at the window edge (Juan 2026-12-19). The photo is
                // window-sized and pulled up by the title bar height. The
                // blurred picture does not line up with the wallpaper any
                // more: since `dfa2ff3` the wallpaper is centred on the
                // chat. The sidebar's overflow-hidden clips it (and it
                // follows window resizes, read from `window.bounds()` every
                // frame). GPUI has no object-position, so the crop is
                // centred instead of the skin's `center 55%` (RESULTS.md,
                // piece 10 step 5).
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .child(
                            div()
                                .absolute()
                                .top(theme::TITLE_H * -1.)
                                .left_0()
                                .w(window.bounds().size.width)
                                .h(window.bounds().size.height)
                                .child(
                                    img(sidebar_photo)
                                        .size_full()
                                        .object_fit(ObjectFit::Cover)
                                        .with_fallback(|| div().into_any_element()),
                                )
                                .on_prepaint({
                                    let probe = probe.clone();
                                    move |bounds, _, _| {
                                        probe.borrow_mut().insert("photo".into(), bounds);
                                    }
                                }),
                        )
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .bg(theme::nn_sidebar_overlay())
                                .on_prepaint({
                                    let probe = probe.clone();
                                    move |bounds, _, _| {
                                        probe.borrow_mut().insert("wash".into(), bounds);
                                    }
                                }),
                        ),
                )
                // The neon edge: GPUI gradients take two stops, so the
                // skin's cyan→magenta→amber fade keeps the first two.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(px(1.))
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(theme::nn_cyan(), 0.),
                            linear_color_stop(theme::nn_magenta(), 1.),
                        )),
                )
                // Big centred flames (Juan 2026-12-24): the glass neon
                // sign leads the sidebar — above New session, from side to
                // side: the same 8 px each side as the button, and it
                // grows and shrinks with the drag. 10 px of space above
                // it, 4 px below; no line under it. It was the JKZERO logo
                // (`brand_logo.svg`).
                .child(
                    div()
                        .px(px(8.))
                        .pt(px(10.))
                        .pb(px(4.))
                        .child(
                            div()
                                .w(px(logo_w))
                                .h(px(logo_h))
                                .on_prepaint({
                                    let probe = probe.clone();
                                    move |bounds, _, _| {
                                        probe.borrow_mut().insert("sidebar-logo".into(), bounds);
                                    }
                                })
                                .child(
                                    img("brand_sign.png")
                                        .size_full()
                                        .object_fit(ObjectFit::Contain)
                                        .with_fallback(|| div().into_any_element()),
                                ),
                        ),
                )
                // New session: the bigger button (Juan 2026-12-24) — the
                // width it has today, 8 px from each side of the sidebar,
                // 56 px high; radius 12, a 1.5 px `#FF2E88` edge, the
                // `#FF2E88` glow at alpha `0x55` with 16 px blur, the
                // `#0A0308EB` fill; hover fills `#FF2E88` at alpha `0x26`,
                // pressed at `0x40`. The content is a child div — the kit's
                // label ignores the text size, as the effort control in
                // composer.rs: the plus and "New session", 21 px bold in
                // `#FFD6E8`, centred both ways.
                .child({
                    let button = Button::new("new-session")
                        .accessibility_label("New session")
                        .h(px(56.))
                        .custom(
                            ButtonCustomVariant::new(cx)
                                .color(theme::nn_magenta())
                                .foreground(theme::nn_new_session_text())
                                .hover(theme::nn_new_session_hover())
                                .active(theme::nn_new_session_active()),
                        )
                        .bg(theme::nn_new_session_bg())
                        // The 1.5 px edge: the kit's numbered border
                        // methods take whole pixels, this one takes any.
                        .border(px(1.5))
                        .border_color(theme::nn_new_session_border())
                        .text_color(theme::nn_new_session_text())
                        .rounded(px(12.))
                        .shadow(vec![BoxShadow::new(
                            px(0.),
                            px(0.),
                            theme::nn_new_session_glow(),
                        )
                        .blur_radius(px(16.))])
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_center()
                                .gap(px(10.))
                                .text_size(px(21.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme::nn_new_session_text())
                                // The plus: two bars, 16 x 2.5 and 2.5 x
                                // 16 px, crossed at their centres in
                                // `#FF2E88`, each with the `0x80` alpha
                                // glow at 6 px blur.
                                .child(
                                    div()
                                        .relative()
                                        .w(px(16.))
                                        .h(px(16.))
                                        .child(
                                            div()
                                                .absolute()
                                                .left_0()
                                                .top(px(6.75))
                                                .w(px(16.))
                                                .h(px(2.5))
                                                .bg(theme::nn_magenta())
                                                .shadow(vec![BoxShadow::new(
                                                    px(0.),
                                                    px(0.),
                                                    theme::nn_new_session_plus_glow(),
                                                )
                                                .blur_radius(px(6.))]),
                                        )
                                        .child(
                                            div()
                                                .absolute()
                                                .left(px(6.75))
                                                .top_0()
                                                .w(px(2.5))
                                                .h(px(16.))
                                                .bg(theme::nn_magenta())
                                                .shadow(vec![BoxShadow::new(
                                                    px(0.),
                                                    px(0.),
                                                    theme::nn_new_session_plus_glow(),
                                                )
                                                .blur_radius(px(6.))]),
                                        ),
                                )
                                .child("New session"),
                        )
                        .on_click({
                            let weak = weak.clone();
                            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                if let Some(view) = weak.upgrade() {
                                    view.update(cx, |view, cx| {
                                        view.new_session(cx)
                                    });
                                }
                            }
                        });
                    div()
                        // The 8 px each side the button has today; the whole
                        // area takes the click.
                        .px(px(8.))
                        // The sign's wrapper leaves 4 px below it; these
                        // 10 px make the spec's 14 px between the neon sign
                        // and the button.
                        .pt(px(10.))
                        // 18 px between the button and the search field (the
                        // field has no top padding of its own).
                        .pb(px(18.))
                        .child(button)
                })
                // Sessions task STEP 3: the search field under "New
                // session" — the text box's colours (sunken `#02060A`,
                // 1 px `#124752` edge that turns cyan with focus, radius
                // 8). Typing filters the rows by label and folder at once;
                // from three characters, after a 300 ms pause, it also asks
                // the engine (`session/search`). Esc clears the field;
                // Ctrl+K focuses it.
                .child(self.sidebar_search_field(weak.clone(), window, cx))
                // The probed flex item wraps the scrollable: the probe then
                // measures the sidebar's row region (the layout the test
                // checks), not the scroll content inside it.
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .on_prepaint({
                            let probe = probe.clone();
                            move |bounds, _, _| {
                                probe.borrow_mut().insert("session-rows".into(), bounds);
                            }
                        })
                        .child(
                            // The 2026-12-26 task: the virtualized list —
                            // the viewport carries the scrollbar; the rows
                            // carry their own 8 px of side padding and the
                            // 10 px of spacing (the wrapper of the render
                            // closure above). Rustia redesign 2 (Juan
                            // 2026-12-24): the list keeps 8 px of side
                            // padding, and the cards sit 10 px apart.
                            div()
                                .size_full()
                                .min_w_0()
                                .child(rows_list)
                                .vertical_scrollbar(&self.sidebar_list_state),
                        ),
                )
                // Sidebar task step 3: the drag handle on the right edge,
                // above everything (last child, so topmost): 240..=480 px,
                // double click restores the default 300.
                .child(self.width_handle(WidthHandle::Sidebar, &weak))
                .into_any_element()
        });

        sidebar
    }

    /// The 2026-12-26 task: the sidebar list's item model — the group
    /// labels and the rows, in today's order, then the "In conversations"
    /// heading with its hits and the "Archived (n)" toggle. The list
    /// builds only the visible items (plus a little overdraw); this model
    /// drives the splice: a row's entry carries its index in `rows` and
    /// its height key, so a change to either splices the list and the row
    /// is measured again.
    fn build_sidebar_items(&self, tz_offset: i64, today: i64) -> Vec<SidebarItem> {
        let mut items: Vec<SidebarItem> = Vec::new();
        let mut last_group: Option<SidebarGroup> = None;
        for (ix, row) in self.rows.iter().enumerate() {
            // Sessions task STEP 3: archived rows leave the list unless
            // the "Archived (n)" toggle shows them, and the search
            // field's filter hides the rest — label and folder at once.
            if !self.row_visible(row) {
                continue;
            }
            let group = sidebar_group(local_day_number(row.updated, tz_offset), today);
            if last_group != Some(group) {
                items.push(SidebarItem::Group(group));
                last_group = Some(group);
            }
            items.push(SidebarItem::Row {
                ix,
                key: self.row_height_key(row),
            });
        }
        // Sessions task STEP 3: the "In conversations" section — the
        // `session/search` hits the live filter does not already show
        // (they were found by their content alone), under the group
        // heading, each with its snippet: muted text, the match in
        // cyan. Rustia redesign 2 (Juan 2026-12-24): the heading takes
        // the group-heading style — 16 px bold, nn_dim_ink.
        let hits = self.conversation_hits();
        if !hits.is_empty() {
            items.push(SidebarItem::HitsHeader);
            for hit in hits {
                items.push(SidebarItem::Hit {
                    id: hit.session_id.clone(),
                });
            }
        }
        // Sessions task STEP 3: the "Archived (n)" toggle at the bottom
        // of the list — muted; a click shows or hides the archived rows.
        if self.archived_count() > 0 {
            items.push(SidebarItem::ArchivedToggle);
        }
        items
    }

    /// The 2026-12-26 task: sync the ListState with the item model. An
    /// empty model resets (there is nothing to scroll); a filled one
    /// splices the first-to-last differing range — gpui's splice keeps
    /// the scroll anchor (proportional below the range, at its start
    /// inside), so a refresh that reorders rows keeps the position.
    fn sync_sidebar_list(&mut self, items: &[SidebarItem]) {
        if items == self.sidebar_items.as_slice() {
            return;
        }
        let old_len = self.sidebar_items.len();
        if old_len == 0 {
            self.sidebar_list_state.reset(items.len());
        } else if items.is_empty() {
            self.sidebar_list_state.splice(0..old_len, 0);
        } else {
            let mut first: Option<usize> = None;
            let mut last: Option<usize> = None;
            for ix in 0..old_len.max(items.len()) {
                if self.sidebar_items.get(ix) != items.get(ix) {
                    first.get_or_insert(ix);
                    last = Some(ix);
                }
            }
            if let (Some(first), Some(last)) = (first, last) {
                self.sidebar_list_state
                    .splice(first..last + 1, items.len() - first);
            }
        }
        self.sidebar_items = items.to_vec();
    }

    /// The 2026-12-26 task: the height-relevant facts of a row — the
    /// shape (quick / task / running), whether a running row carries its
    /// current task item, and the label's length (a task row's title
    /// wraps to two lines). The item model carries it, so a change
    /// splices the list and the row is measured again — the cached
    /// height of a row that changed shape off screen would clip it.
    fn row_height_key(&self, row: &SessionRow) -> RowHeightKey {
        let kind = if row.running {
            RowKind::Running
        } else if row.files_changed.is_some()
            || row.worked_ms >= TASK_ROW_MIN_WORKED_MS
            || row.waiting_approval
        {
            RowKind::Task
        } else {
            RowKind::Quick
        };
        let has_current = kind == RowKind::Running
            && self
                .sessions
                .get(&row.id)
                .and_then(|chat| {
                    step_count(
                        chat.state.todos.as_deref().unwrap_or_default(),
                        chat.state.todos_stale,
                    )
                })
                .is_some_and(|count| count.current_content.is_some());
        RowHeightKey {
            kind,
            has_current,
            title_len: row.label.len(),
        }
    }

    /// The live data a running row reads (sidebar task step 2,
    /// correction 1b): the task list (done/total and the current item),
    /// the turn's elapsed time and the row's own time-left estimate —
    /// from the session this view knows and the table
    /// [`ChatView::sidebar_block`] computed.
    fn sidebar_live(
        &self,
        row: &SessionRow,
        etas: &Rc<RefCell<HashMap<String, Option<String>>>>,
    ) -> Option<RunningLive> {
        if !row.running {
            return None;
        }
        let mut live = self.sessions.get(&row.id).map(|chat| {
            let todos = chat.state.todos.clone().unwrap_or_default();
            // STEP 1 of the status strip task: the same pure
            // count as the composer's task line — the word and
            // the current position ("STEP 3/4"), not the
            // finished count.
            let count = step_count(&todos, chat.state.todos_stale);
            let elapsed = elapsed_label(chat.started);
            RunningLive {
                step_text: count
                    .as_ref()
                    .map(|c| format!("{} {}/{}", c.word, c.current, c.total)),
                // Rustia redesign 2 (Juan 2026-12-24): the same
                // fraction the title bar's steps use —
                // `StepCount::progress` — for the running card's
                // progress bar. None with no task list: the bar
                // does not draw.
                progress: count.as_ref().map(|c| c.progress as f32),
                // Window dock task STEP 2: the step text next to
                // the counter already says "STEP 3/4" — the item
                // text does not repeat it (display only).
                current: count
                    .and_then(|c| c.current_content)
                    .map(|text| strip_step_prefix(&text)),
                elapsed,
                // Correction 1b: filled below, from the row's
                // own session.
                eta: None,
            }
        })?;
        // Correction 1b: the row's own time-left estimate, read from
        // the table computed above.
        live.eta = etas.borrow().get(&row.id).cloned().flatten();
        Some(live)
    }

    /// One sidebar row's card (Rustia redesign 2, Juan 2026-12-24) — the
    /// three kinds and the rename box exactly as the list drew them
    /// before virtualization (the 2026-12-26 task): the list builds only
    /// the visible rows, and this builds one.
    #[allow(clippy::too_many_arguments)]
    fn sidebar_row_element(
        &self,
        row: &SessionRow,
        live: Option<RunningLive>,
        pointer_in: bool,
        probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        weak: &WeakEntity<ChatView>,
        clock: &str,
        title_line_width: f32,
        title_measure: &dyn Fn(char) -> f32,
    ) -> AnyElement {
        let active = self.active.as_deref() == Some(row.id.as_str());
        // Sidebar task step 2: the row's folder and kind.
        let folder = folder_display(&row.cwd);
        let is_task = row.files_changed.is_some()
            || row.worked_ms >= TASK_ROW_MIN_WORKED_MS
            || row.running
            || row.waiting_approval;
        let weak_row = weak.clone();
        let session_id = row.id.clone();
        // Rustia redesign 2 (Juan 2026-12-24): every row is a card —
        // radius 10, a 1 px edge, 12 px by 10 px of padding. The open
        // session and the running one carry the lit colours; the card
        // waiting for approval wears the amber edge. The 3 px bar on
        // the active row's left edge goes away. Neon over darkness
        // point 3 (Juan 2026-12-24): the waiting card keeps the
        // normal fill and shadows — only its edge goes amber.
        let card_open = active || row.running;
        let card_bg = if card_open && !row.waiting_approval {
            theme::nn_row_open_bg()
        } else {
            theme::nn_row_card_bg()
        };
        let card_border = if row.waiting_approval {
            theme::nn_amber()
        } else if card_open {
            theme::nn_cyan()
        } else {
            theme::nn_row_card_border()
        };
        // Neon over darkness point 3 (Juan 2026-12-24): the title's
        // colour reads the state — the open, running and waiting
        // cards keep today's pale pink, the normal card's title goes
        // #D8BCC9.
        let title_color = if active || row.running || row.waiting_approval {
            theme::nn_new_session_text()
        } else {
            theme::nn_row_title()
        };
        // Sidebar task step 2, dock-polish task STEP 3: the hover
        // tooltip — full label, full path, turns, worked time,
        // finish clock and change reports. The hover opens the card
        // beside the sidebar after 500 ms (the show task in
        // ChatView); the row's bounds feed its placement.
        //
        // The tooltip bug (Juan 2026-12-24): GPUI keeps the last
        // pointer position, so once the pointer leaves the window the
        // next redraw would count the row under the old position as
        // hovered again and the tooltip card would come back. The
        // hover listener and the hover style attach only while the
        // pointer is inside the window; without the listener the
        // row's hover state stays false, and the tooltip works again
        // when the pointer returns.
        let tooltip_data = RowTooltip {
            id: row.id.clone(),
            label: row.label.clone(),
            path: row.cwd.clone(),
            turns: row.turns,
            worked_ms: row.worked_ms,
            clock: clock.to_string(),
            files_changed: row.files_changed,
            added: row.added,
            removed: row.removed,
        };
        let mut row_el = div()
            .id(format!("session-row-{}", row.id))
            .relative()
            .flex()
            .flex_col()
            .px(px(12.))
            .py(px(10.))
            .rounded(px(10.))
            .border_1()
            .border_color(card_border)
            .bg(card_bg)
            .cursor_pointer()
            .on_prepaint({
                let probe = probe.clone();
                let key = format!("session-row-{}", row.id);
                move |bounds, _, _| {
                    probe.borrow_mut().insert(key.clone(), bounds);
                }
            });
        if pointer_in {
            let weak_hover = weak.clone();
            let hover_id = row.id.clone();
            row_el = row_el.on_hover(move |hovered: &bool, _: &mut Window, cx: &mut App| {
                let Some(view) = weak_hover.upgrade() else {
                    return;
                };
                let data = tooltip_data.clone();
                let id = hover_id.clone();
                view.update(cx, move |v, cx| {
                    if *hovered {
                        v.row_hover = Some(id.clone());
                        v.show_row_tooltip_after_delay(data, cx);
                        // Sessions task STEP 3: the hover "⋯" button
                        // reads `row_hover` — the repaint it needs
                        // comes from here.
                        cx.notify();
                    } else {
                        v.row_hover_leave(&id, cx);
                        cx.notify();
                    }
                });
            });
            // Hover: the card's edge goes cyan (the open session is
            // already cyan, so it does not change there).
            row_el = row_el.hover(|style| style.border_color(theme::nn_cyan()));
        }
        row_el = row_el.on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            if let Some(view) = weak_row.upgrade() {
                view.update(cx, |v, cx| v.open_session(&session_id, cx));
            }
        });
        // Neon over darkness point 3 (Juan 2026-12-24): every card
        // carries two shadows — a soft glow and a black drop — and
        // the glow's colour and size read the state: the normal
        // card's #22E4F2 at 0x1A with 10 px blur, the open session's
        // at 0x55 with 14 px, the running one at 0x80 with 16 px;
        // the waiting card keeps the normal glow. The black one —
        // #000000 at 0xBF, 12 px blur, 4 px down — stays on all of
        // them.
        let (glow, glow_blur) = if row.waiting_approval {
            (theme::nn_row_card_glow(), 10.)
        } else if row.running {
            (theme::nn_row_running_glow(), 16.)
        } else if card_open {
            (theme::nn_row_open_glow(), 14.)
        } else {
            (theme::nn_row_card_glow(), 10.)
        };
        row_el = row_el.shadow(vec![
            BoxShadow::new(px(0.), px(0.), glow).blur_radius(px(glow_blur)),
            BoxShadow::new(px(0.), px(4.), theme::nn_row_card_shadow())
                .blur_radius(px(12.)),
        ]);
        // Sidebar task step 2: the row's content by kind. Sessions
        // task STEP 3: a renamed row's content is the rename text
        // box instead — the label edits in place.
        let renaming_row = self.renaming.as_deref() == Some(row.id.as_str());
        if renaming_row {
            row_el = row_el.child(
                div()
                    .w_full()
                    .child(
                        Input::new(&self.rename_input)
                            .appearance(false)
                            .w_full(),
                    ),
            );
        } else if row.running {
            row_el = row_el.children(running_row_children(
                row,
                live.as_ref(),
                clock,
                title_color,
                probe,
                title_line_width,
                title_measure,
            ));
        } else if is_task {
            row_el = row_el.children(task_row_children(
                row,
                clock,
                &folder,
                title_color,
                title_line_width,
                title_measure,
            ));
        } else {
            row_el = row_el.children(quick_row_children(row, clock));
        }
        // Rustia redesign 2 (Juan 2026-12-24): the running card
        // carries a 5 px rounded progress bar at its bottom — track
        // #17474D, fill #FFB347 — with the same fraction the title
        // bar uses for its steps. No bar when the session has no
        // steps. The bar sits inside the card's 10 px corner radius
        // on each side so it stays within the card's straight bottom
        // edge.
        if row.running {
            if let Some(fraction) = live.as_ref().and_then(|live| live.progress) {
                row_el = row_el.child(
                    div()
                        .absolute()
                        .left(px(10.))
                        .right(px(10.))
                        .bottom_0()
                        .h(px(5.))
                        .rounded_full()
                        .bg(theme::nn_progress_track())
                        .child(
                            div()
                                .h_full()
                                .w(relative(fraction))
                                .rounded_full()
                                .bg(theme::nn_progress_fill()),
                        ),
                );
            }
        }
        // Sessions task STEP 3: rename edits the label in place —
        // Enter saves, Esc cancels, and an empty text brings back
        // the automatic label (the engine's empty title removes the
        // custom one). The keys are captured on the row wrapper,
        // like the composer captures them for the "@" popup: while
        // the row renames they act and stop; otherwise they pass.
        let weak_rename_enter = weak.clone();
        let weak_rename_escape = weak.clone();
        row_el = row_el
            .capture_action(move |_: &InputEnter, window: &mut Window, cx: &mut App| {
                let Some(view) = weak_rename_enter.upgrade() else {
                    return;
                };
                if view.read(cx).renaming.is_some() {
                    view.update(cx, |view, cx| view.save_rename(window, cx));
                    cx.stop_propagation();
                }
            })
            .capture_action(move |_: &InputEscape, window: &mut Window, cx: &mut App| {
                let Some(view) = weak_rename_escape.upgrade() else {
                    return;
                };
                if view.read(cx).renaming.is_some() {
                    view.update(cx, |view, cx| view.cancel_rename(window, cx));
                    cx.stop_propagation();
                }
            });
        // Sessions task STEP 3: the "⋯" button appears on hover and
        // opens the row's menu — the same builder the right click
        // uses. The wrapper stops the press from reaching the row:
        // a ⋯ press must not open the session.
        if !renaming_row && self.row_hover.as_deref() == Some(row.id.as_str()) {
            let weak_more = weak.clone();
            let more_id = row.id.clone();
            let more_archived = row.archived;
            let more_can_archive = !row.running && !row.waiting_approval;
            row_el = row_el.child(
                div()
                    // The id makes the wrapper stateful, which is
                    // what carries the fluent `on_click` in this
                    // gpui; the stop keeps a ⋯ press from opening
                    // the session underneath.
                    .id(format!("row-more-wrap-{}", row.id))
                    .absolute()
                    .right(px(6.))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                    })
                    .child(
                        Button::new(format!("row-more-{}", row.id))
                            .label("⋯")
                            .text()
                            .text_color(theme::nn_dim_ink())
                            .dropdown_menu(move |menu, window, cx| {
                                ChatView::row_menu(
                                    menu,
                                    &weak_more,
                                    &more_id,
                                    more_archived,
                                    more_can_archive,
                                    window,
                                    cx,
                                )
                            }),
                    )
                    // Observed like the row: the layout test
                    // clicks the wrapper by id and checks the
                    // press never opened the session.
                    .test_support(),
            );
        }
        // Sessions task STEP 3: the right click opens the row's
        // menu — the same builder the hover "⋯" button uses.
        let weak_menu = weak.clone();
        let menu_id = row.id.clone();
        let menu_archived = row.archived;
        let menu_can_archive = !row.running && !row.waiting_approval;
        // context_menu wraps the row, so it shadows the binding
        // instead of reassigning it. The row registers for UI
        // observation (`.test_support()` — transparent in
        // production, an observation node under test): the layout
        // tests right click it by id.
        let row_el = row_el
            .test_support()
            .context_menu(move |menu, window, cx| {
            ChatView::row_menu(
                menu,
                &weak_menu,
                &menu_id,
                menu_archived,
                menu_can_archive,
                window,
                cx,
            )
        });
        row_el.into_any_element()
    }

    /// One "In conversations" hit (Sessions task STEP 3): the label (or
    /// "untitled") over the snippet — muted text, the match in cyan.
    fn sidebar_hit_element(
        &self,
        hit: &session_actions::SearchHit,
        weak: &WeakEntity<ChatView>,
    ) -> AnyElement {
        let weak_hit = weak.clone();
        let hit_id = hit.session_id.clone();
        let hit_label = if hit.label.is_empty() {
            "untitled".to_string()
        } else {
            hit.label.clone()
        };
        let snippet = hit.snippet.clone();
        let query = self.session_filter.clone();
        let mut hit_el = div()
            .id(format!("in-conversation-{}", hit.session_id))
            .px_3()
            .py_1()
            .cursor_pointer()
            .flex()
            .flex_col()
            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(view) = weak_hit.upgrade() {
                    view.update(cx, |v, cx| v.open_session(&hit_id, cx));
                }
            });
        hit_el = hit_el.child(
            div()
                .text_size(px(13.))
                .child(row_muted(hit_label)),
        );
        hit_el = hit_el.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .text_size(px(12.))
                .children(
                    session_actions::snippet_spans(&snippet, &query)
                        .into_iter()
                        .map(|(text, is_match)| {
                            let color = if is_match {
                                theme::nn_cyan()
                            } else {
                                theme::nn_dim_ink()
                            };
                            div().text_color(color).child(text).into_any_element()
                        }),
                ),
        );
        hit_el.test_support().into_any_element()
    }

    /// The "Archived (n)" toggle at the bottom of the list (Sessions
    /// task STEP 3) — muted; a click shows or hides the archived rows.
    fn sidebar_archived_toggle(&self, weak: &WeakEntity<ChatView>) -> AnyElement {
        let archived_count = self.archived_count();
        let weak_toggle = weak.clone();
        div()
            .id("archived-toggle")
            .px_3()
            .py_1()
            .cursor_pointer()
            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(view) = weak_toggle.upgrade() {
                    view.update(cx, |view, cx| view.toggle_show_archived(cx));
                }
            })
            .child(row_muted(format!("Archived ({archived_count})")))
            .test_support()
            .into_any_element()
    }

    /// Sessions task STEP 3: the sidebar's search field — the text box's
    /// colours (the dock's sunken `#02060A`, the 1 px `#124752` edge that
    /// turns cyan with focus, radius 8), the live row filter's input and
    /// the home of the debounced `session/search` (session_actions.rs).
    /// Esc clears the field; with an empty field the action goes on to the
    /// window (its Esc stops the turn). Ctrl+K focuses it from anywhere in
    /// the chat context (main.rs).
    fn sidebar_search_field(
        &self,
        weak: WeakEntity<ChatView>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let focused = self
            .session_search
            .read(cx)
            .presentation()
            .focus_handle()
            .is_focused(window);
        let border = if focused {
            theme::dock_textbox_focus()
        } else {
            theme::dock_textbox_border()
        };
        let weak_escape = weak.clone();
        div()
            .px_2()
            .pb_2()
            .child(
                div()
                    .id("session-search")
                    .w_full()
                    .bg(theme::dock_textbox_bg())
                    .border_1()
                    .border_color(border)
                    .rounded(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .child(
                        Input::new(&self.session_search)
                            .appearance(false)
                            .w_full(),
                    )
                    // Esc clears the field; an empty field passes the
                    // action on (the window's Esc stops the turn).
                    .capture_action(move |_: &InputEscape, window: &mut Window, cx: &mut App| {
                        let Some(view) = weak_escape.upgrade() else {
                            return;
                        };
                        if view.read(cx).session_filter.trim().is_empty() {
                            return;
                        }
                        view.update(cx, |view, cx| {
                            let input = view.session_search.clone();
                            input.update(cx, |s, cx| {
                                s.set_value("", &mut *window, cx);
                            });
                            // The field's Change listener does not fire for
                            // a programmatic set, so the filter state is
                            // synced here.
                            view.on_session_search_changed(window, cx);
                        });
                        cx.stop_propagation();
                    })
                    // Observed so the layout test can check the field's
                    // bounds inside the window.
                    .test_support(),
            )
            .into_any_element()
    }

}

/// The tooltip bug fix (Juan 2026-12-24): GPUI keeps the last pointer
/// position, so once the pointer leaves the window the next redraw would
/// count the row under the old position as hovered again and the tooltip
/// card would come back. The row's hover listener and hover style attach
/// only while this says the pointer is inside the window; without the
/// listener the row's hover state stays false, so the tooltip works again
/// when the pointer returns. Under `cfg!(test)` it is always true: the
/// test window always answers false for `is_window_hovered`, and the hover
/// tests need the listener.
fn pointer_inside(window: &Window) -> bool {
    if cfg!(test) {
        true
    } else {
        window.is_window_hovered()
    }
}
