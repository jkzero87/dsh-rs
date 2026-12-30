use super::*;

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

/// The live data a running sidebar row reads (sidebar task step 2): the task
/// list's step count, current item, the turn's elapsed time and, correction
/// 1b, the row's own time-left estimate.
struct RunningLive {
    /// "STEP 3/4" / "TASK 2/4" / "DONE 4/4" from [`step_count`], or `None`
    /// with no task list.
    step_text: Option<String>,
    current: Option<String>,
    elapsed: Option<String>,
    /// Rustia redesign 2 (Juan 2026-12-24): `StepCount::progress` as f32 —
    /// the same fraction the title bar's steps use — or `None` with no task
    /// list, which is also when the running card's progress bar hides.
    progress: Option<f32>,
    /// Correction 1b: the session's own estimate text ("20–40m left"), or
    /// `None` when the rule says show nothing.
    eta: Option<String>,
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
fn row_muted(text: impl IntoElement) -> AnyElement {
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
    // Does the whole title fit the two lines? The walk mirrors gpui's
    // wrap_line: every word leads with its separator, except the first on
    // its line; a word wider than the line starts a fresh line — gpui
    // keeps the words before it at a word boundary — and is broken between
    // characters, each piece carrying at most line_width.
    let mut lines = 1usize;
    let mut used = 0.;
    for word in words.iter() {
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
fn task_row_children(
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
        .flex_1()
        .min_w_0()
        .text_size(theme::TEXT_BODY)
        .font_weight(FontWeight::BOLD)
        // Neon over darkness point 3 (Juan 2026-12-24): the title's
        // colour reads the state — #D8BCC9 on the normal card, the lit
        // #FFD6E8 on the open, running and waiting ones.
        .text_color(title_color)
        .line_clamp(2)
        .child(title);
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
fn running_row_children(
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
fn quick_row_children(row: &SessionRow, clock: &str) -> Vec<AnyElement> {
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

// ---------------------------------------------------------------------------
// Design task step 4: the grouped sidebar. Rows are bucketed by the local
// date of the last update (the row text is the engine's `label`, sidebar task
// step 2). The app has no date crate, so the local UTC offset is read once
// from libc's `localtime_r` (no new crate: an `extern "C"` declaration only).
// ---------------------------------------------------------------------------

/// The four sidebar groups (design task step 4), in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidebarGroup {
    Today,
    Yesterday,
    Last7Days,
    Older,
}

impl SidebarGroup {
    /// The heading that heads the group (design task step 4). Rustia
    /// redesign 2 (Juan 2026-12-24): normal case, no slashes.
    fn label(self) -> &'static str {
        match self {
            SidebarGroup::Today => "Today",
            SidebarGroup::Yesterday => "Yesterday",
            SidebarGroup::Last7Days => "Last 7 days",
            SidebarGroup::Older => "Older",
        }
    }
}

/// Which group a session falls into for a given local day (design task step
/// 4). `today` is today's local day number; days at or after it are Today, the
/// day before is Yesterday, the rest within seven days are Last7Days, and
/// anything older is Older.
pub(crate) fn sidebar_group(row_day: i64, today: i64) -> SidebarGroup {
    if row_day >= today {
        SidebarGroup::Today
    } else if row_day == today - 1 {
        SidebarGroup::Yesterday
    } else if row_day >= today - 7 {
        SidebarGroup::Last7Days
    } else {
        SidebarGroup::Older
    }
}

/// The heading that heads a sidebar group (design task step 4). Rustia
/// redesign 2 (Juan 2026-12-24): no longer the 12 px mono hud label —
/// 16 px bold, nn_dim_ink, normal case without the slashes.
fn group_header(group: SidebarGroup) -> AnyElement {
    div()
        .px_3()
        .pt_3()
        .pb_1()
        .text_size(px(16.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::nn_dim_ink())
        .child(group.label())
        .into_any_element()
}

/// The 2026-12-26 task: one item of the virtualized sidebar list — a
/// group label, a session row, the "In conversations" heading, a search
/// hit or the "Archived (n)" toggle, in today's order. The list builds
/// only the visible items (plus a little overdraw); the model drives
/// the splice.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SidebarItem {
    Group(SidebarGroup),
    /// A session row: its index in `ChatView::rows` — the model is
    /// rebuilt every frame before the list lays out, so the index is
    /// valid while the row is built — and its height key.
    Row { ix: usize, key: RowHeightKey },
    HitsHeader,
    Hit { id: String },
    ArchivedToggle,
}

/// The height-relevant facts of a sidebar row (the 2026-12-26 task):
/// the shape (quick / task / running), whether a running row carries
/// its current task item, and the label's length — a task row's title
/// wraps to two lines. The item model carries it, so a change splices
/// the list and the row is measured again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowHeightKey {
    kind: RowKind,
    has_current: bool,
    title_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Quick,
    Task,
    Running,
}

/// The 2026-12-26 task: the list's overdraw — 40 px past the visible
/// area ("a little"), so scrolling does not pop cards in.
pub(crate) const SIDEBAR_LIST_OVERDRAW: Pixels = px(40.);

/// The "In conversations" heading (Sessions task STEP 3) — the
/// group-heading style: 16 px bold, nn_dim_ink.
fn hits_header() -> AnyElement {
    div()
        .id("in-conversations")
        .px_3()
        .pt_3()
        .pb_1()
        .text_size(px(16.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::nn_dim_ink())
        .child("In conversations")
        .test_support()
        .into_any_element()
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
