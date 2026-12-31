//! The title bar: the menu button, the name, the project, the task with its
//! seals, the badges, the graphics cards and the neon line under them.
//! Moved out of main.rs on 2026-12-24, unchanged.

use super::*;

impl ChatView {
    pub(crate) fn title_bar_block(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        weak: WeakEntity<ChatView>,
        probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
        sidebar_width: f32,
    ) -> Div {
        // The kit title bar (Juan 2026-12-18): the sidebar toggle, the
        // session's name as the label, and working minimize/maximize/close
        // on Linux.
        // Closing removes the window, which drops this ChatView and its
        // Client; the client's Drop closes the server's stdin pipe, so the
        // server exits. The wrapper carries the layout probe so the test can
        // assert the bar's bounds.
        //
        // Rustia redesign 1 (Juan 2026-12-24): one bar across the whole
        // window, left to right — the sidebar toggle, the brand, the
        // project, the task, the badges, the GPU cells and the window
        // buttons the kit draws at the end.
        // Rustia split buttons (Juan 2026-12-30): the two jobs split — the
        // left button is settings only and dispatches OpenSettings on
        // click, and the hide button sits last in the brand cell, at its
        // right end, dispatching ToggleSidebar. Each dispatches on its own
        // window. Each probe stays on its button so the layout test keeps
        // its bounds.
        // Rustia name (Juan 2026-12-24): the settings button is a square of
        // its own — 42 x 42 px, 8 px from the window's left edge, centred in
        // height: radius 10, fill #02060A, 1 px #22E4F2 border, the cyan
        // shadow at alpha 0x40 with 8 px blur, the ⚙ centred in it at 20 px
        // in nn_cyan. Hover fills #22E4F2 at alpha 0x1F. The probe stays on
        // the button so the layout test keeps its bounds.
        let settings_button = Button::new("settings-button")
            .child(
                div()
                    .text_size(px(20.))
                    .text_color(theme::nn_cyan())
                    .whitespace_nowrap()
                    .child("⚙"),
            )
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(Hsla::from(rgb(0x22E4F2)))
                    .foreground(theme::nn_cyan())
                    .hover(Hsla::from(rgb(0x22E4F2)).alpha(0x1F as f32 / 255.)),
            )
            .w(px(42.))
            .h(px(42.))
            .ml(px(8.))
            .rounded(px(10.))
            .bg(Hsla::from(rgb(0x02060A)))
            .border_1()
            .border_color(Hsla::from(rgb(0x22E4F2)))
            .shadow(vec![BoxShadow::new(
                px(0.),
                px(0.),
                Hsla::from(rgb(0x22E4F2)).alpha(0x40 as f32 / 255.),
            )
            .blur_radius(px(8.))])
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("settings-button".into(), bounds);
                }
            })
            // The settings button toggles (Juan 2026-12-31): open, the click
            // closes the settings; closed, it dispatches OpenSettings as
            // today. Ctrl+, is untouched.
            .on_click({
                let weak = weak.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let closed = weak.upgrade().map_or(false, |view| {
                        view.update(cx, |view, cx| {
                            if view.settings_open {
                                view.settings_open = false;
                                cx.notify();
                                true
                            } else {
                                false
                            }
                        })
                    });
                    if !closed {
                        window.dispatch_action(Box::new(OpenSettings), cx);
                    }
                }
            });
        // The hide button (Juan 2026-12-30): the same square as the settings
        // one, last in the brand cell at its right end, 8 px from the cell's
        // right border; ☰ at 20 px in nn_cyan, and it dispatches
        // ToggleSidebar on click.
        let hide_button = Button::new("sidebar-hide")
            .child(
                div()
                    .text_size(px(20.))
                    .text_color(theme::nn_cyan())
                    .whitespace_nowrap()
                    .child("☰"),
            )
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(Hsla::from(rgb(0x22E4F2)))
                    .foreground(theme::nn_cyan())
                    .hover(Hsla::from(rgb(0x22E4F2)).alpha(0x1F as f32 / 255.)),
            )
            .w(px(42.))
            .h(px(42.))
            .rounded(px(10.))
            .bg(Hsla::from(rgb(0x02060A)))
            .border_1()
            .border_color(Hsla::from(rgb(0x22E4F2)))
            .shadow(vec![BoxShadow::new(
                px(0.),
                px(0.),
                Hsla::from(rgb(0x22E4F2)).alpha(0x40 as f32 / 255.),
            )
            .blur_radius(px(8.))])
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("sidebar-hide".into(), bounds);
                }
            })
            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                window.dispatch_action(Box::new(ToggleSidebar), cx);
            });
        // The "+" button (Juan 2026-12-30): only with the sidebar hidden, the
        // New session button left in the sidebar — the same square as the
        // other two, after the hide button inside the brand cell, 8 px from
        // it; it dispatches NewSession on click, the action Ctrl+N
        // dispatches. The "+" is not text (Juan 2026-12-31): two bars in
        // nn_cyan, 18 x 2 px and 2 x 18 px, radius 1, crossed in the exact
        // centre of the button.
        // The bars are the wrapper's children, not the Button's (Juan
        // 2026-12-31): the Button's content box has side padding and cuts
        // them. The wrapper is relative, 42 x 42 and flex_shrink_0 — the
        // Button first, with no child of its own, then the two bars drawn
        // over it, absolute at left 12 top 20 at 18 x 2 px and left 20 top
        // 12 at 2 x 18 px, the same colour and radius. The bars take no
        // mouse handler, so the click still reaches the Button.
        // The probe lives on the wrapper, not on the Button: the Button's
        // own prepaint canvas reports its content box (border and padding
        // inset), while the wrapper's padding box is the Button's whole
        // 42 x 42 square.
        let new_session_button = div()
            .relative()
            .w(px(42.))
            .h(px(42.))
            .flex_shrink_0()
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("title-new-session".into(), bounds);
                }
            })
            .child(
                Button::new("title-new-session")
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .color(Hsla::from(rgb(0x22E4F2)))
                            .foreground(theme::nn_cyan())
                            .hover(Hsla::from(rgb(0x22E4F2)).alpha(0x1F as f32 / 255.)),
                    )
                    .w(px(42.))
                    .h(px(42.))
                    .rounded(px(10.))
                    .bg(Hsla::from(rgb(0x02060A)))
                    .border_1()
                    .border_color(Hsla::from(rgb(0x22E4F2)))
                    .shadow(vec![BoxShadow::new(
                        px(0.),
                        px(0.),
                        Hsla::from(rgb(0x22E4F2)).alpha(0x40 as f32 / 255.),
                    )
                    .blur_radius(px(8.))])
                    .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        window.dispatch_action(Box::new(NewSession), cx);
                    }),
            )
            .child(
                div()
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("title-plus-h".into(), bounds);
                        }
                    })
                    .absolute()
                    .left(px(12.))
                    .top(px(20.))
                    .w(px(18.))
                    .h(px(2.))
                    .rounded(px(1.))
                    .bg(theme::nn_cyan()),
            )
            .child(
                div()
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("title-plus-v".into(), bounds);
                        }
                    })
                    .absolute()
                    .left(px(20.))
                    .top(px(12.))
                    .w(px(2.))
                    .h(px(18.))
                    .rounded(px(1.))
                    .bg(theme::nn_cyan()),
            );
        // The brand cell (Rustia name, Juan 2026-12-24): the two text lines
        // are gone — in their place the name artwork, brand_name.svg. The
        // cell keeps its width rule and its 1 px #22E4F2 right border: open,
        // the toggle plus the cell span exactly the sidebar's width — while
        // it is dragged too — and the border lands on the sidebar's edge,
        // the hide button the cell's last child 8 px from that border;
        // closed, the cell is as wide as its content — settings button, 16
        // px, the letters, 16 px, the hide button, 8 px, the "+" button, 8
        // px, the border. The nn_title_left background lives on the group
        // below, so it also covers the toggle, from the window's left edge,
        // with no gap.
        // Rustia proportions (Juan 2026-12-31): the letters' width L. Open:
        // the sidebar width less 170 — the settings button's 8 px margin and
        // 42 px, the hide button's 42 px and the cell's 8 px right padding,
        // and the air on each side up to the buttons — clamped to
        // 103.5..144 px; at 310 px the letters are 140 px with at least
        // 30 px of air on each side. Hidden: 144 px in a window of 1300 px
        // or more, 103.5 px narrower. s scales the artwork: its letters are
        // 103.5 x 13 px of the 120 x 29 px image, with 8 px of transparent
        // margin on each side for the glow.
        let letters_w = if self.sidebar {
            (sidebar_width - 170.).clamp(103.5, 144.)
        } else if f32::from(window.bounds().size.width) >= 1300. {
            144.
        } else {
            103.5
        };
        let s = letters_w / 103.5;
        // The brand_name box is exactly the letters, L x 13*s, relative; the
        // image inside is absolute at left -8*s and top -8*s, 120*s x 29*s,
        // so the box is the letters and the glow goes out of it without
        // being cut.
        let brand_name = div()
            .relative()
            .w(px(letters_w))
            .h(px(13. * s))
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("brand-name".into(), bounds);
                }
            })
            .child(
                div()
                    .absolute()
                    .left(px(-8. * s))
                    .top(px(-8. * s))
                    .w(px(120. * s))
                    .h(px(29. * s))
                    .child(
                        img("brand_name.svg")
                            .w_full()
                            .h_full()
                            .object_fit(ObjectFit::Contain)
                            .with_fallback(|| div().into_any_element()),
                    ),
            );
        let brand_cell = div()
            .id("brand-cell")
            .flex()
            .flex_row()
            .items_center()
            .pl(px(16.))
            .pr(px(8.))
            .h(theme::TITLE_H)
            .border_r_1()
            .border_color(Hsla::from(rgb(0x22E4F2)))
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("brand-cell".into(), bounds);
                }
            });
        // The toggle plus the brand cell: with the sidebar open the group
        // spans the live sidebar width (the drag resizes it every frame);
        // closed, the group is as wide as its content. The brand background
        // covers the group — the toggle included — from the window's left
        // edge, with no gap. Open, the name is an absolute layer over the
        // whole group, so its centre is the centre of the whole sidebar
        // width, right above the neon sign: no click handler, and under the
        // menu button — the layer is the group's first child, the settings
        // button the second and the brand cell the last, the hide button
        // its own child at the cell's right end.
        let left_group = if self.sidebar {
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .w(px(sidebar_width))
                .bg(theme::nn_title_left())
                .relative()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(brand_name),
                )
                .child(settings_button)
                .child(brand_cell.flex_1().justify_end().child(hide_button))
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .bg(theme::nn_title_left())
                .child(settings_button)
                .child(
                    brand_cell
                        .child(brand_name)
                        .child(hide_button.ml(px(16.)))
                        .child(new_session_button.ml(px(8.))),
                )
        };
        // The title bar's session name and status badges (Juan 2026-12-23):
        // the active session's row label — nothing while it has no row
        // (Juan 2026-12-31): the "New session" words are gone — then the two
        // badges at the right. Each badge hides at zero, and a click opens
        // the first row of its kind that is not the active session.
        let session_label = self
            .active
            .as_deref()
            .and_then(|id| self.rows.iter().find(|row| row.id == id))
            .map(|row| row.label.clone());
        // The badges count only the other sessions: the active one is on
        // screen, so the sidebar's own view of it is the one that matters.
        let working_count = self
            .rows
            .iter()
            .filter(|row| {
                row.running
                    && !row.waiting_approval
                    && self.active.as_deref() != Some(row.id.as_str())
            })
            .count();
        let needs_you_count = self
            .rows
            .iter()
            .filter(|row| {
                row.waiting_approval
                    && self.active.as_deref() != Some(row.id.as_str())
            })
            .count();
        let working_badge = div()
            .id("title-working-badge")
            .mx(px(8.))
            .cursor_pointer()
            .bg(theme::nn_badge_working_bg())
            .text_color(theme::nn_badge_working_text())
            .font_family(theme::MONO)
            .text_size(px(14.))
            .px(px(9.))
            .py(px(3.))
            .rounded(px(4.))
            .child(format!("{working_count} WORKING"))
            .on_click({
                let weak = weak.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |view, cx| {
                            let target = view
                                .rows
                                .iter()
                                .find(|row| {
                                    row.running
                                        && !row.waiting_approval
                                        && view.active.as_deref() != Some(row.id.as_str())
                                })
                                .map(|row| row.id.clone());
                            if let Some(id) = target {
                                view.open_session(&id, cx);
                            }
                        });
                    }
                }
            });
        let needs_you_badge = div()
            .id("title-needs-you-badge")
            .mx(px(8.))
            .cursor_pointer()
            .bg(theme::nn_badge_needs_you_bg())
            .border_1()
            .border_color(theme::nn_badge_needs_you_border())
            .text_color(theme::nn_badge_needs_you_text())
            .font_family(theme::MONO)
            .text_size(px(14.))
            .px(px(9.))
            .py(px(3.))
            .rounded(px(4.))
            .child(format!("{needs_you_count} NEEDS YOU"))
            .on_click({
                let weak = weak.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |view, cx| {
                            let target = view
                                .rows
                                .iter()
                                .find(|row| {
                                    row.waiting_approval
                                        && view.active.as_deref() != Some(row.id.as_str())
                                })
                                .map(|row| row.id.clone());
                            if let Some(id) = target {
                                view.open_session(&id, cx);
                            }
                        });
                    }
                }
            });
        // Title status task (Juan 2026-12-23): the git text and the graphics
        // cards read the last background refresh (`start_title_status`);
        // nothing shows until the first read answers.
        //
        // Rustia redesign 1 point 4: the git text is the project cell's
        // second line — one 16 px line with " · " shown as ", " (example:
        // "main, 3 changed"), in the state colour of today; without " · "
        // the branch alone keeps its colour.
        let git_line = self
            .title_status
            .as_ref()
            .and_then(|status| status.git.clone())
            .map(|text| {
                let color = match text.split_once(" · ") {
                    Some((_, rest)) if rest.ends_with("up to date") => {
                        Hsla::from(rgb(0x7FD6DE))
                    }
                    Some((_, rest)) if rest.ends_with("changed") => theme::nn_amber(),
                    Some((_, rest)) if rest.ends_with("to push") => {
                        Hsla::from(rgb(0xFF6FAE))
                    }
                    Some((_, _)) => Hsla::from(rgb(0x9DBDC2)),
                    None => theme::nn_ink(),
                };
                div()
                    .text_size(px(16.))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_color(color)
                    .child(text.replace(" · ", ", "))
            });
        // Rustia redesign 1 point 4: the project cell — the folder's last
        // part ("~" for the home folder) at 20 px bold over the git text,
        // 14 px of side padding and 140 px of text at most, cut with an
        // ellipsis. With the sidebar closed the session name follows after
        // the hairline, as today — only with a row label (Juan 2026-12-31):
        // no row, neither the name nor the hairline. The long name task
        // (Juan 2026-12-31): the name never passes 140 px — the width
        // project_w already counts for it — and in a window narrower than
        // 1500 px neither the name nor the hairline draws.
        let project_folder = {
            let folder = self.title_status_folder();
            let is_home = std::env::var("HOME").is_ok_and(|home| {
                let home = home.trim_end_matches('/');
                !home.is_empty() && folder == home
            });
            if is_home {
                "~".to_string()
            } else {
                std::path::Path::new(&folder)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| ".".into())
            }
        };
        let project_cell = div()
            .id("project-cell")
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .h(theme::TITLE_H)
            .px(px(14.))
            .bg(theme::nn_title_middle())
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("project-cell".into(), bounds);
                }
            })
            // The long name task (Juan 2026-12-31): in a window narrower
            // than 1500 px neither the name nor the hairline draws, and
            // project_w drops its 155 px.
            .when(
                !self.sidebar && f32::from(window.bounds().size.width) >= 1500.,
                |this| {
                    // No row, no words (Juan 2026-12-31): with no row label
                    // neither the name text nor the hairline is added; with
                    // one both show exactly as today.
                    match session_label {
                        Some(label) => this
                            .child(
                                div()
                                    .on_prepaint({
                                        let probe = probe.clone();
                                        move |bounds, _, _| {
                                            probe
                                                .borrow_mut()
                                                .insert("title-session-name".into(), bounds);
                                        }
                                    })
                                    .ml(px(8.))
                                    .min_w_0()
                                    .max_w(px(140.))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme::nn_new_session_text())
                                    .child(label),
                            )
                            .child(
                                div()
                                    .on_prepaint({
                                        let probe = probe.clone();
                                        move |bounds, _, _| {
                                            probe
                                                .borrow_mut()
                                                .insert("title-session-hairline".into(), bounds);
                                        }
                                    })
                                    .flex_shrink_0()
                                    .w(px(1.))
                                    .h(px(14.))
                                    .bg(rgb(0x1F4A54))
                                    .ml(px(12.))
                                    .mr(px(12.)),
                            ),
                        None => this,
                    }
                },
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .max_w(px(140.))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::nn_ink())
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(project_folder),
                    )
                    .when_some(git_line, |this, line| this.child(line)),
            );
        let gpu_cards: Vec<title_status::GpuCard> = self
            .title_status
            .as_ref()
            .map_or_else(Vec::new, |status| status.gpus.clone());
        // Rustia redesign 1 point 6: one cell per graphics card — the
        // label, the memory figure and the temperature in one row, the
        // used/total bar below it. The bar at the bottom edge goes away.
        let gpu_cells: Vec<gpui::Stateful<Div>> = if gpu_cards.len() == 2 {
            // The yin-yang task (Juan 2026-12-28): with exactly two cards the
            // two GPU cells become one taijitu cell whose halves are the two
            // cards — 400 px, the same total width as the two cells it
            // replaces, so the width sums below do not change.
            let apart = self
                .title_status
                .as_ref()
                .map_or(false, |status| status.separate);
            vec![yinyang::yinyang_cell(
                &gpu_cards[0],
                &gpu_cards[1],
                self.yinyang_angle,
                apart,
                &probe,
            )]
        } else {
            gpu_cards
                .iter()
                .enumerate()
                .map(|(index, card)| {
                // Every card gets a label: "GPU" alone, "GPU 1", "GPU 2" ...
                // with two or more cards.
                let label = if gpu_cards.len() >= 2 {
                    format!("GPU {}", index + 1)
                } else {
                    "GPU".to_string()
                };
                let used_gb = f64::from(card.used_mb) / 1024.;
                let total_gb = f64::from(card.total_mb) / 1024.;
                // The temperature paints its own colour along the cold-to-hot
                // stops (Juan 2026-12-30).
                let temp_tint = theme::temp_color(card.temp_c);
                let fill_fraction = if card.total_mb > 0 {
                    card.used_mb as f32 / card.total_mb as f32
                } else {
                    0.
                };
                div()
                    .id(format!("gpu-card-{index}"))
                    .flex_shrink_0()
                    .w(px(200.))
                    .h(theme::TITLE_H)
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(5.))
                    .px(px(12.))
                    .bg(theme::nn_title_right())
                    .border_l_1()
                    .border_color(Hsla::from(rgb(0xFF2E88)))
                    .on_prepaint({
                        let probe = probe.clone();
                        let name = format!("gpu-card-{index}");
                        move |bounds, _, _| {
                            probe.borrow_mut().insert(name.clone(), bounds);
                        }
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .whitespace_nowrap()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .text_color(theme::nn_dim_ink())
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme::nn_ink())
                                    .child(format!("{:.1} / {:.0} GB", used_gb, total_gb)),
                            )
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(temp_tint)
                                    .child(format!("{}°", card.temp_c)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(5.))
                            .rounded_full()
                            .bg(Hsla::from(rgb(0x2A0F20)))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fill_fraction))
                                    .rounded_full()
                                    .bg(Hsla::from(rgb(0xFF2E88)))
                                    .shadow(vec![BoxShadow::new(
                                        px(0.),
                                        px(0.),
                                        Hsla::from(rgb(0xFF2E88)).alpha(0.4),
                                    )
                                    .blur_radius(px(8.))]),
                            ),
                    )
                })
                .collect()
        };
        // Window task: the time and the steps leave the bottom dock for the
        // title bar. Big centred flames (Juan 2026-12-24): the time column
        // on the right, its width from the text it holds; the steps group
        // centred over the whole cell — both ways — in the free width the
        // two time reserves leave; the end sign centred over the whole cell
        // when the free width holds it. The time always ends 14 px from the
        // cell's right edge, as it always has.
        let title_task = self.title_task();
        let window_w = f32::from(window.bounds().size.width);
        let sidebar_part = if self.sidebar {
            sidebar_width
        } else {
            // The settings button, 16 px, the letters, 16 px, the hide
            // button, 8 px, the "+" button, 8 px and the 1 px border:
            // L + 183 (Juan 2026-12-31).
            letters_w + 183.
        };
        // The project cell: 14 px of padding each side around the 140 px
        // text cap; closed, the session name and the hairline join it —
        // the long name task (Juan 2026-12-31): in a window narrower than
        // 1500 px neither draws, so the 155 px is not added.
        let project_w = 168.
            + if self.sidebar {
                0.
            } else if window_w >= 1500. {
                155.
            } else {
                0.
            };
        // The time column's width: the larger of 11 px per character of
        // the time value and 8 px per character of the time detail.
        let time_w = title_task.as_ref().map_or(0., |task| {
            (11. * task.time_value.chars().count() as f32)
                .max(8. * task.time_detail.chars().count() as f32)
        });
        // The task cell's own width: the window width, the sidebar, the
        // project cell, 200 px per GPU card and 110 px for the window
        // buttons.
        let cell_w = window_w - sidebar_part - project_w
            - 200. * gpu_cards.len() as f32
            - 110.;
        // The free width the steps group has: the cell less the two time
        // reserves — each the 14 px padding, the time column and 12 px
        // more.
        let free_w = cell_w - 2. * (14. + time_w + 12.);
        // The seal size: the largest even size from 38 down to 18 px for
        // which the count, the 12 px and the seals fit in free_w — 14 px
        // per character for the count, the gap between seals the size
        // divided by 8, rounded. When not even 18 px fits the bar takes
        // the seals' place: the rest of free_w after the count and the
        // 12 px, at most 220 px. With an end sign the steps hide; with no
        // counter neither draws.
        let (seal_px, bar_w) = match title_task.as_ref() {
            Some(task) if task.end_sign.is_none() => match task.counter.as_ref() {
                Some(count) => {
                    let count_w = 14.
                        * format!("{}/{}", count.current, count.total)
                            .chars()
                            .count() as f32;
                    let total = count.total as f32;
                    let gaps = count.total.saturating_sub(1) as f32;
                    let mut sizes: Vec<f32> = (18..=38).step_by(2).map(|s| s as f32).collect();
                    sizes.reverse();
                    match sizes
                        .into_iter()
                        .find(|seal| {
                            let gap = (seal / 8.).round();
                            count_w + 12. + total * seal + gaps * gap <= free_w
                        }) {
                        Some(seal) => (Some(seal), 0.),
                        None => (None, (free_w - count_w - 12.).clamp(0., 220.)),
                    }
                }
                None => (None, 0.),
            },
            _ => (None, 0.),
        };
        let task_cell = div()
            .id("task-cell")
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w_0()
            .h(theme::TITLE_H)
            .px(px(14.))
            .bg(theme::nn_title_middle())
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("task-cell".into(), bounds);
                }
            })
            .when_some(title_task, |this, task| {
                // The end sign fills the title bar: it is centred over the
                // cell, so to end above the bar's last 2 px — the neon
                // line — its height is capped at 58 px. The height is the
                // largest that fits both ways — min(58, free_w * 26 /
                // width26) — and the width keeps the aspect: width26 *
                // height / 26. At 26 px or more the sign centres over the
                // whole cell; below 26 px it keeps the row's first place
                // at 26 px high. With a sign the steps hide: no counter,
                // no seals, no item text — the jobs text alone may still
                // show.
                let has_sign = task.end_sign.is_some();
                let sign_box = task.end_sign.map(|(_, w26)| {
                    let h = 58_f32.min(free_w * 26. / w26);
                    if h >= 26. {
                        (w26 * h / 26., h, true)
                    } else {
                        (w26, 26., false)
                    }
                });
                let sign_centres = sign_box.map(|(_, _, centred)| centred);
                let mut row = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .whitespace_nowrap()
                    // A long step text shrinks instead of pushing the
                    // graphics cell out of the title bar.
                    .min_w_0()
                    .w_full();
            // The fighting-game sign (Rustia redesign 1 point 5): the last
            // turn's end — FINISHED, KO or STOPPED — drawn at the width and
            // height sign_box picked, so it fills the bar. Neon over
            // darkness point 4 (Juan 2026-12-24): its centre is the centre
            // of the whole cell — an absolute layer over the full cell
            // centres it and carries no click handler; too short to centre,
            // it keeps the row's first place at 26 px. With a sign the steps
            // hide: no counter, no seals, no item text.
            let make_sign = |file: &'static str, w: f32, h: f32| {
                div()
                    .flex_shrink_0()
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("end-sign".into(), bounds);
                        }
                    })
                    .child(
                        img(file)
                            .w(px(w))
                            .h(px(h))
                            .object_fit(ObjectFit::Contain)
                            .with_fallback(|| div().into_any_element()),
                    )
            };
            if sign_centres != Some(true) {
                if let (Some((file, _)), Some((w, h, _))) = (task.end_sign, sign_box) {
                    row = row.child(make_sign(file, w, h));
                }
            }
            let counter = if has_sign { None } else { task.counter };
            // Big centred flames (Juan 2026-12-24): the steps group's
            // second line — the current step's text, and the jobs text of
            // today after it when background jobs run. With an end sign
            // the step text hides; the jobs text alone may still show.
            let line2_text = {
                let step = if has_sign {
                    None
                } else {
                    task.item_text.as_deref()
                };
                match (step, task.jobs_text.as_deref()) {
                    (Some(step), Some(jobs)) => Some(format!("{step} · {jobs}")),
                    (Some(step), None) => Some(step.to_string()),
                    (None, Some(jobs)) => Some(jobs.to_string()),
                    (None, None) => None,
                }
            };
            // Rustia redesign 1 point 5: the time column — the value in
            // its colour of today at 20 px bold, its detail below in
            // one 16 px line ("2-15m left", "usually 12m",
            // "finished 13:52"). Neon over darkness point 4 (Juan
            // 2026-12-24): the time and its detail always sit at the
            // right end of the cell, 14 px from its edge, in every
            // state — `ml_auto` pushes the column against the cell's
            // right padding.
            let mut time = div()
                .flex_shrink_0()
                .ml_auto()
                .flex()
                .flex_col()
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("task-time".into(), bounds);
                    }
                })
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::BOLD)
                        .whitespace_nowrap()
                        .text_color(task.time_color)
                        .child(task.time_value.clone()),
                );
            if !task.time_detail.is_empty() {
                time = time.child(
                    div()
                        .text_size(px(16.))
                        .text_color(theme::nn_dim_ink())
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(task.time_detail.clone()),
                );
            }
            row = row.child(time);
            // The steps group (Big centred flames, Juan 2026-12-24): one
            // group whose centre is the centre of the whole cell, both
            // ways — the absolute layer below centres it. Line 1: the
            // count in the amber of today at 26 px bold, 12 px, then the
            // seals — no joining lines between them — in the size that
            // fits, or the progress bar when not even 18 px fits. Line 2,
            // centred under line 1: the current step's text in 15 px dim
            // ink, one line at most free_w wide, cut with an ellipsis,
            // the jobs text joining it. A click on the group folds the
            // todo card, as the step column did.
            let mut group_el = None;
            if counter.is_some() || line2_text.is_some() {
                let weak_counter = weak.clone();
                let mut group = div()
                    .id("steps-group")
                    .flex()
                    .flex_col()
                    .items_center()
                    .cursor_pointer()
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak_counter.upgrade() {
                            view.update(cx, |view, cx| {
                                if let Some(chat) = view.active_chat_mut() {
                                    chat.todo_folded = !chat.todo_folded;
                                }
                                cx.notify();
                            });
                        }
                    })
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("steps-group".into(), bounds);
                        }
                    });
                if let Some(count) = &counter {
                    let mut line = div()
                        .flex()
                        .flex_row()
                        .items_center();
                    line = line.child(
                        div()
                            .text_size(px(26.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(Hsla::from(rgb(0xFFB52E)))
                            .whitespace_nowrap()
                            // The count's line height (Rustia name, Juan
                            // 2026-12-24): 30 px, so the group's two lines
                            // leave the neon line clear.
                            .line_height(px(30.))
                            .child(format!("{}/{}", count.current, count.total)),
                    );
                    line = line.child(div().w(px(12.)));
                    match seal_px {
                        Some(seal_px) => {
                            // The burning seals: one seal per step, the
                            // gap between seals the size divided by 8,
                            // rounded; no joining lines. The current
                            // step's seal sits on a round shadow:
                            // #FFB52E at alpha 0x66 with 10 px blur.
                            let gap = (seal_px / 8.).round();
                            let mut seals = div()
                                .id("title-seals")
                                .flex_shrink_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(gap))
                                .on_prepaint({
                                    let probe = probe.clone();
                                    move |bounds, _, _| {
                                        probe.borrow_mut().insert("title-seals".into(), bounds);
                                    }
                                });
                            for i in 0..count.total {
                                let src = if i < count.completed {
                                    "seal_done.svg"
                                } else if count.half == Some(i) {
                                    "seal_now.svg"
                                } else {
                                    "seal_next.svg"
                                };
                                let seal = img(src)
                                    .w(px(seal_px))
                                    .h(px(seal_px))
                                    .object_fit(ObjectFit::Contain)
                                    .with_fallback(|| div().into_any_element());
                                seals = seals.child(if count.half == Some(i) {
                                    div()
                                        .w(px(seal_px))
                                        .h(px(seal_px))
                                        .rounded_full()
                                        .shadow(vec![BoxShadow::new(
                                            px(0.),
                                            px(0.),
                                            Hsla::from(rgb(0xFFB52E))
                                                .alpha(0x66 as f32 / 255.),
                                        )
                                        .blur_radius(px(10.))])
                                        .child(seal)
                                        .into_any_element()
                                } else {
                                    seal.into_any_element()
                                });
                            }
                            line = line.child(seals);
                        }
                        None => {
                            // Not even 18 px fits: the rounded bar in
                            // place of the seals — 8 px high, the rest of
                            // free_w after the count and the 12 px, at
                            // most 220 px, track #2A1C0A, fill #FFB52E
                            // at the progress fraction.
                            line = line.child(
                                div()
                                    .w(px(bar_w))
                                    .h(px(8.))
                                    .rounded_full()
                                    .bg(Hsla::from(rgb(0x2A1C0A)))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(count.progress as f32))
                                            .rounded_full()
                                            .bg(Hsla::from(rgb(0xFFB52E))),
                                    ),
                            );
                        }
                    }
                    group = group.child(line);
                }
                if let Some(text) = line2_text {
                    group = group.child(
                        div()
                            .max_w(px(free_w.max(0.)))
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(15.))
                            .text_color(theme::nn_dim_ink())
                            .whitespace_nowrap()
                            // The step text's line height (Rustia name,
                            // Juan 2026-12-24): 18 px, the group ends at
                            // least 2 px above the neon line.
                            .line_height(px(18.))
                            .child(text),
                    );
                }
                group_el = Some(group);
            }
            let mut cell_el = this.child(row);
            // The sign's centring layer: over the full cell, centring its
            // child, no click handler (Neon over darkness point 4, Juan
            // 2026-12-24).
            if sign_centres == Some(true) {
                if let (Some((file, _)), Some((w, h, _))) = (task.end_sign, sign_box) {
                    cell_el = cell_el.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(make_sign(file, w, h)),
                    );
                }
            }
            // The steps group's layer: over the whole cell, centring the
            // group both ways.
            if let Some(group) = group_el {
                cell_el = cell_el.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(group),
                );
            }
            cell_el
            });
        // Rustia redesign 1 point 2: the neon line along the bar's bottom
        // edge, over the full window width — the left half #22E4F2 to
        // #8A2BE2, the right half #8A2BE2 to #FF2E88. Neon over darkness
        // (Juan 2026-12-24): both halves glow at alpha 0x40 with an 8 px
        // blur (neon_half).
        let title_bar = div()
            .flex_shrink_0()
            .relative()
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("title-bar".into(), bounds);
                }
            })
            .child(
                TitleBar::new()
                    // Window task: the taller bar in Dosis. Rustia redesign
                    // 1: 62 px, and the kit's 12 px left padding goes — the
                    // toggle sits flush with the window edge so the toggle
                    // plus the brand cell span exactly the sidebar's width.
                    .h(theme::TITLE_H)
                    // Piece 10 step 5: smoked glass `#040E14B3` over the
                    // wallpaper instead of the kit's mix gradient; the
                    // bottom hairline is `--nn-line` via the theme token.
                    .bg(theme::nn_title_bar())
                    .pl(px(0.))
                    .child(left_group)
                    .child(project_cell)
                    .child(task_cell)
                    .when(!self.sidebar && working_count > 0, |this| {
                        this.child(working_badge)
                    })
                    .when(needs_you_count > 0, |this| this.child(needs_you_badge))
                    .children(gpu_cells),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(2.))
                    .flex()
                    .flex_row()
                    .child(neon_half(0x22E4F2, 0x8A2BE2, 0x22E4F2, 0x40))
                    .child(neon_half(0x8A2BE2, 0xFF2E88, 0xFF2E88, 0x40)),
            );
        title_bar
    }
}

/// One half of the title bar's neon line (Rustia redesign 1, Juan
/// 2026-12-24): a horizontal gradient from `from` to `to` with an 8 px
/// glow of `glow` at `glow_alpha` — Neon over darkness (Juan 2026-12-24):
/// alpha `0x40` on both halves, 8 px blur — as wide as its share of the
/// bar.
fn neon_half(from: u32, to: u32, glow: u32, glow_alpha: u8) -> Div {
    div()
        .flex_1()
        .h(px(2.))
        .bg(linear_gradient(
            90.,
            linear_color_stop(Hsla::from(rgb(from)), 0.),
            linear_color_stop(Hsla::from(rgb(to)), 1.),
        ))
        .shadow(vec![BoxShadow::new(
            px(0.),
            px(0.),
            Hsla::from(rgb(glow)).alpha(f32::from(glow_alpha) / 255.),
        )
        .blur_radius(px(8.))])
}
