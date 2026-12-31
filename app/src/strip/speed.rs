//! The dock's SPEED cell: the gauge row, its label, the detail rows and the colour helpers.
use super::*;

/// The 2026-12-26 design task: the wide dock's SPEED cell — a row, centred
/// vertically, 420 px wide with the dock's 18 px of padding at both sides:
/// the 200 px gauge at the left, an 18 px gap and the column with the rest
/// (166 px). The column is 180 px tall, centred in the 216 px dock, with
/// its three blocks spread by `justify_between` and no gap:
/// 1. the label SPEED — 24 px tall, centred in the column, Dosis bold
///    20 px in the cell's colour;
/// 2. two rows of 40 px, one under the other with no gap — avg, then
///    cache. Each row has two halves of 82 px: the name centred in the
///    left half (Dosis medium 20 px, `dock_cell_muted`), the value centred
///    in the right half (Dosis bold 34 px, `gauge_text`); nothing is
///    aligned to the right. The middle of the small letters of the name
///    and the middle of the digits stand on the row's centre line (y=20):
///    the name's baseline at y=24.5 and the value's at y=32 from the row's
///    top, placed with [`crate::gauge::text_baseline`], as gauge.rs places
///    the rate — not with items_center. The avg mark is a canvas triangle
///    (gauge.rs's way, `PathBuilder::fill()`), pointing down, 10 x 8 px in
///    the gauge's amber, centred on y=20 of its row, in an absolute
///    element whose right edge is 6 px before the word's left edge — it
///    never moves the word off centre;
/// 3. the caption "last 30 steps" (14 px, line height 18, centred in the
///    column), 4 px and the chart ([`strip_columns_chart`]) at 38 px, as
///    wide as the column.
///
/// The dock task: during a two-agent turn (`pair` carries the open
/// agents' values) the column is the full row's height and shows, instead
/// of the chart, the "avg tok/s" title (18 px, once) and the NOW column —
/// one block per agent (the letter 34 px bold and the average 44 px bold
/// on line 1, the word and its time 18 px on line 2), the thin line and
/// the "tasks joined" line (18 px). The phase time at the bottom left is
/// not drawn while two agents are open — each agent shows its own time;
/// the lamp stays.
///
/// The row is tall enough for the 200 px gauge — the gauge is the tallest
/// item, so the row is never under it. The narrow dock keeps the three-row
/// cell instead.
#[allow(clippy::too_many_arguments)]
pub(super) fn speed_gauge_row(
    needle_rate: f32,
    // The dock task: the second needle's spring `x` during a two-agent
    // turn; `None` draws today's single needle.
    needle_b_x: Option<f32>,
    number: Option<u32>,
    tremble_amp: f32,
    needle_t: f32,
    avg: Option<u32>,
    cache: Option<u8>,
    tokens_written: u64,
    step_rates: &[u32],
    // The dock task: during a two-agent turn the agents' NOW rows and the
    // task line, the 2026-12-30 task the running join's time, and the
    // build task the running build's time — `Some((rows, tasks, joining,
    // building))`; `None` keeps today's avg/cache rows and the chart.
    pair: Option<(
        &[pair_state::PairAgentRow],
        Option<(usize, Option<usize>, usize)>,
        Option<Duration>,
        Option<Duration>,
    )>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    window: &Window,
    // The 2026-12-26 task: the lamp in the corner beside the dial — the
    // element already carries its own tooltip; and the time in the
    // current phase ("8s", "3m"), bottom left, only while a turn runs.
    pulse_lamp: AnyElement,
    pulse_time: Option<String>,
    // The 2026-12-26 task: the lamp's label ([`pulse::lamp_label`]) and,
    // with it, the sentence of the lamp's tooltip — the block of the last
    // 30 steps and its bars gives their place to the sentence. `None` for
    // both keeps today's time and bars.
    label: Option<&'static str>,
    sentence: Option<String>,
    // The 2026-12-26 task: whether the gauge draws the needle layers —
    // the needle, the rate number and the hub cap. `false` when the
    // needle rides its own view, the sibling of this window's chat: the
    // sibling paints those layers after this row; the gauge keeps the
    // face, the average mark and the odometer.
    needle_layers: bool,
) -> Div {
    // The 2026-12-26 task: the drawn value — `x` plus the tremble, added
    // only when drawing, never to `x`. The dock task: the second needle's
    // drawn value rides with it during a two-agent turn.
    let drawn = needle_rate + crate::gauge::tremble(needle_t, tremble_amp);
    let drawn_b = needle_b_x.map(|x| x + crate::gauge::tremble(needle_t, tremble_amp));
    // The gauge at the left of the row; it never shrinks.
    let gauge_el =
        crate::gauge::gauge(drawn, drawn_b, number, avg, tokens_written, window, probe, needle_layers)
            .flex_shrink_0();

    // The rows' fonts and their baseline offsets, from the window's own
    // text system — the same one the cell rendered with. The line height
    // only sets the box; the top is placed so the baseline lands on its
    // target (y=24.5 for the name, y=32 for the value) whatever the line
    // height, as gauge.rs places the rate — with
    // [`crate::gauge::text_baseline`], which takes the descent's absolute
    // value.
    let ts = window.text_system();
    let mut name_font = font(theme::DOSSIS_FAMILY);
    name_font.weight = FontWeight::MEDIUM;
    let name_font_id = ts.resolve_font(&name_font);
    let name_lh = px(40.);
    let name_baseline = crate::gauge::text_baseline(
        f32::from(ts.ascent(name_font_id, px(20.))),
        f32::from(ts.descent(name_font_id, px(20.))),
        f32::from(name_lh),
    );
    let name_top = px(24.5 - name_baseline);
    let mut value_font = font(theme::DOSSIS_FAMILY);
    value_font.weight = FontWeight::BOLD;
    let value_font_id = ts.resolve_font(&value_font);
    let value_lh = px(40.);
    let value_baseline = crate::gauge::text_baseline(
        f32::from(ts.ascent(value_font_id, px(34.))),
        f32::from(ts.descent(value_font_id, px(34.))),
        f32::from(value_lh),
    );
    let value_top = px(32.0 - value_baseline);

    // The width of the word "avg": the mark hangs 6 px before its left
    // edge, and the word stands centred in the 82 px left half, so the
    // mark's left edge is at (82 - word) / 2 - 6 - 10 of the half.
    let mut avg_word_w = 0.;
    for ch in "avg".chars() {
        avg_word_w += ts
            .advance(name_font_id, px(20.), ch)
            .map_or(0., |adv| f32::from(adv.width));
    }
    let mark_left = px((82. - avg_word_w) / 2. - 16.);

    // The avg mark: a small canvas drawing the down-pointing triangle
    // (10 px wide, 8 px tall) in the gauge's amber — gauge.rs's way,
    // `PathBuilder::fill()` and `window.paint_path`, not the ▼ character.
    // Centred on y=20 of its row: the row is 40 px, so the top is at 16.
    let avg_mark = canvas(
        move |_, _, _| {},
        move |bounds, _state, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let mut builder = PathBuilder::fill();
            for (i, (x, y)) in [(0., 0.), (10., 0.), (5., 8.)]
                .into_iter()
                .enumerate()
            {
                let wp = point(px(ox + x), px(oy + y));
                if i == 0 {
                    builder.move_to(wp);
                } else {
                    builder.line_to(wp);
                }
            }
            builder.close();
            if let Ok(path) = builder.build() {
                window.paint_path(path, theme::gauge_avg_mark());
            }
        },
    )
    .absolute()
    .top(px(16.))
    .left(mark_left)
    .w(px(10.))
    .h(px(8.));

    // A missing average or cache share reads a dash.
    let avg_value = avg.map_or_else(|| "—".to_string(), |a| a.to_string());
    let cache_value = cache.map_or_else(|| "—".to_string(), |c| format!("{c}%"));

    // The column that takes the rest of the row. One agent: 180 px tall,
    // centred in the dock's row, its three blocks spread by `justify_between`,
    // no gap. Two agents: the full row's height, its content centred with
    // 4 px gaps — the "avg tok/s" title and the NOW column sum to 209 px
    // inside the 214 px row.
    let column = div()
        .on_prepaint(probe_hook(probe, "cell-speed-col".into()))
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .when(pair.is_none(), |this| this.h(px(180.)).justify_between())
        .when(pair.is_some(), |this| this.h_full().justify_center().gap(px(4.)))
        // Block 1: the label — SPEED one agent, 24 px tall, Dosis bold
        // 20 px; "avg tok/s" a two-agent turn, 22 px tall, bold 18 px —
        // both centred in the column, in the cell's colour.
        .child(
            div()
                .on_prepaint(probe_hook(probe, "cell-speed-title".into()))
                .w_full()
                .h(if pair.is_some() { px(22.) } else { px(24.) })
                .flex()
                .items_center()
                .justify_center()
                .whitespace_nowrap()
                .font_family(theme::DOSSIS_FAMILY)
                .font_weight(FontWeight::BOLD)
                .text_size(if pair.is_some() { px(18.) } else { px(20.) })
                .text_color(theme::dock_cell_speed_color())
                .child(if pair.is_some() { "avg tok/s" } else { "SPEED" }),
        )
        // Block 2: one agent — the two rows of 40 px. Two agents — the NOW
        // column: one block per agent, the thin line, the task line.
        .child(
            div()
                .flex()
                .flex_col()
                .when(pair.is_none(), |this| {
                    this.child(speed_detail_row(
                        "avg",
                        "avg",
                        name_top,
                        avg_value,
                        value_top,
                        Some(avg_mark.into_any_element()),
                        probe,
                    ))
                    .child(speed_detail_row(
                        "cache",
                        "cache",
                        name_top,
                        cache_value,
                        value_top,
                        None,
                        probe,
                    ))
                })
                .when_some(pair, |this, (rows, tasks, joining, building)| {
                    this.child(pair_now_column(rows, tasks, joining, building, probe))
                }),
        )
        // Block 3: the caption "last 30 steps" — 14 px, line height 18,
        // centred in the column — 4 px, then the chart at 38 px, as wide
        // as the column. The 2026-12-26 task: with a label, the caption
        // and the chart give their place to the sentence of the lamp's
        // tooltip — 14 px, centred. The 2026-12-30 task: the sentence the
        // caller carries takes one line only, cut with a "…" tail before
        // it comes here. The block keeps the 60 px the caption and the
        // chart filled (18 + 4 + 38), so nothing else moves. The dock task:
        // during a two-agent turn the block gives its space to the rows
        // above.
        .when(pair.is_none(), |this| {
            this.child(
                div()
                    .flex()
                    .flex_col()
                    .when(label.is_none(), |this| {
                    this.child(
                        div()
                            .on_prepaint(probe_hook(probe, "cell-speed-caption".into()))
                            .w_full()
                            .flex()
                            .justify_center()
                            .whitespace_nowrap()
                            .text_size(px(14.))
                            .line_height(px(18.))
                            // The 2026-12-26 task: the caption lost its colour —
                            // it takes the dock's muted cell colour again.
                            .text_color(theme::dock_cell_muted())
                            .child("last 30 steps"),
                    )
                    .child(div().h(px(4.)))
                    // The wrapper keeps the chart's place probed as
                    // `cell-speed-bar`, the chart area the layout tests measure
                    // the 30 slots against.
                    .child(
                        div()
                            .on_prepaint(probe_hook(probe, "cell-speed-bar".into()))
                            .w_full()
                            .child(strip_columns_chart(
                                step_rates,
                                "speed",
                                px(38.),
                                Some(px(1.5)),
                                probe,
                            )),
                    )
                })
                .when_some(sentence, |this, text| {
                    this.child(
                        div()
                            .on_prepaint(probe_hook(probe, "cell-speed-sentence".into()))
                            .w_full()
                            .h(px(60.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(
                                div()
                                    // The 2026-12-30 task: the text's own box,
                                    // probed — the layout tests read its height
                                    // to tell the one-line sentence from more.
                                    .on_prepaint(probe_hook(
                                        probe,
                                        "cell-speed-sentence-text".into(),
                                    ))
                                    .text_size(px(14.))
                                    .line_height(px(18.))
                                    .text_center()
                                    .line_clamp(3)
                                    .text_color(speed_sentence_red())
                                    .child(text),
                            ),
                    )
                }),
            )
        });

    // The 2026-12-26 task: with a label, the label takes the phase time's
    // place at the bottom left corner; without one, the time stands as
    // today — only while a turn runs. Both hang absolute: they never take
    // part in the layout.
    let mut cell = div()
        .on_prepaint(probe_hook(probe, "cell-speed".into()))
        .w(px(420.))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        // The 2026-12-26 task: the lamp and the phase time hang absolute
        // in the cell's corners — they never take part in the layout, so
        // they never touch the dial.
        .relative()
        .bg(linear_gradient(
            180.,
            linear_color_stop(theme::dock_cell_speed_tint(), 0.),
            linear_color_stop(theme::dock_bg_bottom(), 1.),
        ))
        .px(theme::DOCK_CELL_PADDING)
        .child(gauge_el)
        .child(div().w(px(18.)).flex_shrink_0())
        .child(column)
        // The lamp: 8 px from the left and the top, in the empty corner
        // beside the dial.
        .child(
            div()
                .on_prepaint(probe_hook(probe, "cell-speed-lamp".into()))
                .absolute()
                .left(px(8.))
                .top(px(8.))
                .child(pulse_lamp),
        );
    match label {
        Some(text) => cell = cell.child(speed_label_element(text, window, probe)),
        None => {
            // The time in the current phase: bottom left corner, 14 px,
            // muted — only while a turn runs. The wide-dock task: while
            // two agents are open it is not drawn — each agent's line 2
            // already shows its own time. The lamp stays.
            cell = cell.when(pair.is_none(), |cell| {
                cell.when_some(pulse_time, |cell, text| {
                    cell.child(
                        div()
                            .on_prepaint(probe_hook(probe, "cell-speed-time".into()))
                            .absolute()
                            .left(px(14.))
                            .bottom(px(14.))
                            .whitespace_nowrap()
                            .text_size(px(14.))
                            .line_height(px(18.))
                            .text_color(theme::dock_cell_muted())
                            .child(text),
                    )
                })
            });
        }
    }
    cell
}

/// The 2026-12-26 task: the lamp's label in the wide dock's bottom left
/// corner — the phase time's place, bold, 12 px, the gauge's needle red.
/// It must not touch the dial — the circle inscribed in the gauge's box —
/// so the size shrinks, one px at a time, from 12 down to 10 until the
/// label's box clears the circle; 10 px is the floor, never below.
///
/// The dial's geometry, in cell coordinates: the gauge stands at the row's
/// left, past the cell's 18 px of padding, 200 px tall and centred in the
/// row, so its box spans x 18–218 and the circle's centre sits at
/// (118, cell height / 2) — the dock's design height, 216 px, gives
/// (118, 108). The label's box hangs 14 px from the left and the bottom,
/// and the clearance compares the box's closest point to the centre with
/// the radius, the way the layout tests do.
fn speed_label_element(
    text: &str,
    window: &Window,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    let ts = window.text_system();
    let mut font = font(theme::DOSSIS_FAMILY);
    font.weight = FontWeight::BOLD;
    let font_id = ts.resolve_font(&font);
    let centre_x: f32 = 118.0;
    let centre_y: f32 = 108.0;
    let radius: f32 = 100.0;
    let cell_h: f32 = 216.0;
    let left: f32 = 14.0;
    let bottom: f32 = 14.0;
    // The size: 12 while the label's box clears the circle, one px less
    // while it does not, never below 10.
    let mut size: f32 = 12.0;
    loop {
        let width: f32 = text
            .chars()
            .map(|ch| {
                ts.advance(font_id, px(size), ch)
                    .map_or(0., |adv| f32::from(adv.width))
            })
            .sum();
        let height: f32 = size + 3.0;
        let top: f32 = cell_h - bottom - height;
        let near_x = centre_x.clamp(left, left + width);
        let near_y = centre_y.clamp(top, cell_h - bottom);
        let dist = ((centre_x - near_x).powi(2) + (centre_y - near_y).powi(2)).sqrt();
        if dist >= radius || size <= 10.0 {
            break;
        }
        size -= 1.0;
    }
    div()
        .on_prepaint(probe_hook(probe, "cell-speed-label".into()))
        .absolute()
        .left(px(left))
        .bottom(px(bottom))
        .whitespace_nowrap()
        .text_size(px(size))
        .line_height(px(size + 3.0))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::gauge_needle())
        .child(text.to_string())
}

/// The 2026-12-26 task: the sentence's red — the gauge's needle red,
/// lightened (same hue and saturation, higher lightness) until its
/// contrast with the cell's dark bottom — where the block stands — reads
/// at 4.5 to 1 or above. The needle red alone falls just under the floor
/// on `#020609`; one or two steps of lightness clear it.
fn speed_sentence_red() -> Hsla {
    let background = theme::dock_bg_bottom();
    let mut colour = theme::gauge_needle();
    while hsl_contrast(colour, background) < 4.5 && colour.l < 1.0 {
        colour.l = (colour.l + 0.02).min(1.0);
    }
    colour
}

/// The 2026-12-30 task: the lamp's sentence in the wide dock's SPEED cell
/// stands one line only — the whole text when it fits `room` pixels at the
/// sentence's 14 px, and its longest prefix with a "…" tail when it does
/// not. The window's text system shapes the widths, the same one the cell
/// renders with. The tooltip keeps the whole sentence; this cuts the one
/// the cell carries.
pub(super) fn one_line_sentence(text: &str, room: f32, window: &Window) -> String {
    let ts = window.text_system();
    let style = window.text_style();
    let width = |s: &str| {
        f32::from(
            ts.layout_line(
                s,
                px(14.),
                &[TextRun {
                    len: s.len(),
                    font: style.font(),
                    color: Hsla::transparent_black(),
                    ..Default::default()
                }],
                None,
            )
            .width,
        )
    };
    if width(text) <= room {
        return text.to_string();
    }
    let ellipsis_w = width("…");
    let mut out = String::new();
    for ch in text.chars() {
        if width(&format!("{out}{ch}")) + ellipsis_w > room {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

/// The WCAG contrast ratio of two colours, on the sRGB relative luminance
/// — the same computation the theme's contrast tests run, duplicated here
/// because the task names the files this one lives in. The hue is gpui's:
/// a fraction of the circle, 0 to 1.
fn hsl_contrast(a: Hsla, b: Hsla) -> f32 {
    let lum = |c: Hsla| {
        let (r, g, bl) = hsl_to_rgb(c.h, c.s, c.l);
        let lin = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(bl)
    };
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// HSL to sRGB channels in 0..=1 — the same conversion theme.rs's tests
/// use: the hue is gpui's fraction of the circle, 0 to 1.
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    if s == 0.0 {
        return (l, l, l);
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let channel = |t: f32| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 1.0 / 2.0 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    (
        channel(h + 1.0 / 3.0),
        channel(h),
        channel(h - 1.0 / 3.0),
    )
}

/// One of the two 40 px rows of the wide dock's SPEED column: the name
/// centred in the 82 px left half, the value centred in the 82 px right
/// half — nothing aligned to the right. The tops come pre-computed from
/// [`crate::gauge::text_baseline`] (the target baseline minus the font's
/// baseline offset), so the baselines land on y=24.5 (name) and y=32
/// (value) whatever the font metrics. The mark, when there is one, hangs
/// in an absolute element — it never takes part in the layout, so the word
/// stays centred.
#[allow(clippy::too_many_arguments)]
fn speed_detail_row(
    key: &str,
    name: &str,
    name_top: Pixels,
    value: String,
    value_top: Pixels,
    mark: Option<AnyElement>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    div()
        .on_prepaint(probe_hook(probe, format!("cell-speed-{key}-row")))
        .w_full()
        .h(px(40.))
        .relative()
        .flex()
        .flex_row()
        .justify_center()
        .child(
            // The left half: the name, centred; the mark, when there is
            // one, absolute before the word.
            div()
                .w(px(82.))
                .h(px(40.))
                .relative()
                .when_some(mark, |this, mark| this.child(mark))
                .child(
                    div()
                        .on_prepaint(probe_hook(
                            probe,
                            format!("cell-speed-{key}-name"),
                        ))
                        .absolute()
                        .left(px(0.))
                        .top(name_top)
                        .w_full()
                        .h(px(40.))
                        .text_center()
                        .whitespace_nowrap()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(px(20.))
                        .line_height(px(40.))
                        .text_color(theme::dock_cell_muted())
                        .child(name.to_string()),
                ),
        )
        .child(
            // The right half: the value, centred.
            div()
                .w(px(82.))
                .h(px(40.))
                .relative()
                .child(
                    div()
                        .on_prepaint(probe_hook(
                            probe,
                            format!("cell-speed-{key}-value"),
                        ))
                        .absolute()
                        .left(px(0.))
                        .top(value_top)
                        .w_full()
                        .h(px(40.))
                        .text_center()
                        .whitespace_nowrap()
                        .font_family(theme::DOSSIS_FAMILY)
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(34.))
                        .line_height(px(40.))
                        .text_color(theme::gauge_text())
                        .child(value),
                ),
        )
}
