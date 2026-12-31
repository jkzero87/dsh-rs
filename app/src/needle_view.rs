//! The 2026-12-26 task: the needle's own view, and the window's root.
//!
//! A needle tick used to notify [`ChatView`], so gpui rebuilt the whole
//! window every 16 ms. Now the window's root is [`WindowShell`]: the chat
//! behind it, placed with [`Entity::cached`] at full size — gpui copies its
//! last frame while it is not dirty and its bounds hold — and the needle
//! over it, a sibling painted after it. A tick updates [`NeedleView`] and
//! notifies it; the chat behind is reused, and one tick redraws only the
//! needle.
//!
//! [`NeedleView`] draws the layers that move: the needle, the rate number
//! and the hub cap — gauge.rs layers 3, 4 and 6 — plus the yin-yang symbol
//! of the title bar's cell (yinyang.rs), over the same cell ChatView draws,
//! so the symbol turns with the needle ticks without ChatView rendering.
//! The face, the average mark and the odometer stay in ChatView's gauge;
//! the sibling paints after it, so the look and the order hold: average
//! mark, needle, number, cap.
//!
//! Position: the gauge's bounds and the title-bar cell's bounds ride the
//! probe map ChatView's gauge and cell write in their prepaints. The
//! sibling reads them inside its canvas's prepaint callback — the callback
//! runs in the prepaint phase, after ChatView's prepaints have written the
//! bounds; the sibling's own render runs earlier, in the layout phase, so
//! it must not read them there. The element is laid out with
//! `layout_as_root` at the window's size and `prepaint_at` at the window's
//! origin, so the children's window coordinates are right. It carries no
//! mouse listeners: no clicks, no hover.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::{gauge, theme, title_status, ChatView};
use gpui::base::ElementExt as _;
use gpui::*;

/// The window's root view: the chat cached behind, the needle's own view
/// over it. Both children fill the window; the needle paints after the
/// chat, so its layers sit over the gauge ChatView draws.
pub struct WindowShell {
    pub(crate) chat: Entity<ChatView>,
    pub(crate) needle: Entity<NeedleView>,
}

impl Render for WindowShell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .child(
                self.chat
                    .clone()
                    .cached(StyleRefinement::default().size_full()),
            )
            .child(self.needle.clone())
    }
}

/// The needle's own view. It holds what it draws: the needle's `x`, the
/// number, the tremble's amplitude and time. ChatView keeps the spring and
/// the loop; [`ChatView::needle_tick`] pushes these to the view and
/// notifies it — not ChatView — while [`ChatView::needle_on_top`] holds.
///
/// `on_top` mirrors the predicate ChatView writes on every render: while
/// it is false the sibling draws nothing and ChatView draws the whole
/// gauge, so no frame ever carries two needles or none.
pub struct NeedleView {
    /// Whether the sibling draws the needle layers this frame.
    pub(crate) on_top: bool,
    /// The needle's `x` in tok/s — the spring's value, never the drawn
    /// one: the tremble is added here when drawing, as gauge.rs does.
    pub(crate) x: f32,
    /// The dock task: the second needle's drawn x during a two-agent
    /// turn — the spring's `x` plus the tremble, as today's drawn value;
    /// ChatView's tick pushes it while this view is on top. `None` draws
    /// today's single needle.
    pub(crate) needle_b: Option<f32>,
    /// The rate number under the needle — with a live rate the real
    /// rate, without one the needle's `x` rounded; throttled by
    /// ChatView; `None` reads "—" with no rate yet.
    pub(crate) number: Option<u32>,
    /// The tremble's amplitude, from the live rate; 0 without one or
    /// under reduced motion.
    pub(crate) tremble_amp: f32,
    /// The tremble's clock, `t` in seconds, from ChatView's epoch.
    pub(crate) tremble_t: f32,
    /// The yin-yang task (Juan 2026-12-28): the symbol's angle in degrees,
    /// clockwise — the value ChatView holds, pushed by every tick while
    /// this view is on top and by every ChatView render, so the symbol
    /// stays at the same angle in both views when the loop stops.
    pub(crate) yinyang_angle: f32,
    /// The yin-yang task: whether the halves are apart — apart, the
    /// symbol stays still and the sibling draws nothing over the cell;
    /// ChatView's symbol is the one seen.
    pub(crate) yinyang_apart: bool,
    /// The yin-yang task: the two cards, for the eyes' colours — `None`
    /// with any other number of cards, and then the cell does not draw and
    /// the sibling draws no symbol.
    pub(crate) yinyang_cards: Option<(title_status::GpuCard, title_status::GpuCard)>,
    /// The probe map ChatView's gauge writes the `"speed-gauge"` bounds
    /// into — the place the sibling takes its position from — and the
    /// title-bar cell writes the `"gpu-yinyang"` bounds into.
    pub(crate) probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
}

impl NeedleView {
    pub fn new(probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>) -> Self {
        Self {
            on_top: false,
            x: 0.0,
            needle_b: None,
            number: None,
            tremble_amp: 0.0,
            tremble_t: 0.0,
            yinyang_angle: 0.0,
            yinyang_apart: false,
            yinyang_cards: None,
            probe,
        }
    }
}

impl Render for NeedleView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The drawn values are read inside the canvas's prepaint
        // callback, not here: this render runs in the layout phase,
        // before ChatView's prepaint writes the mode and the gauge's
        // bounds; the callback runs after it, in the same frame.
        let needle = cx.entity().clone();
        let probe = self.probe.clone();
        div()
            .size_full()
            .child(canvas(
                move |_bounds, window, cx| {
                    let (on_top, drawn, drawn_b, number, yin_angle, yin_apart, yin_cards) = {
                        let n = needle.read(cx);
                        (
                            n.on_top,
                            n.x + gauge::tremble(n.tremble_t, n.tremble_amp),
                            n.needle_b,
                            n.number,
                            n.yinyang_angle,
                            n.yinyang_apart,
                            n.yinyang_cards.clone(),
                        )
                    };
                    // Off the top, or with no gauge to sit on: nothing —
                    // and the markers the tests read go away, so no frame
                    // carries two needles or none.
                    if !on_top {
                        probe.borrow_mut().remove("needle");
                        probe.borrow_mut().remove("needle-yinyang");
                        return None;
                    }
                    // The borrow ends here, before the map is written
                    // below.
                    let gauge = probe.borrow().get("speed-gauge").copied();
                    let Some(gauge) = gauge else {
                        probe.borrow_mut().remove("needle");
                        probe.borrow_mut().remove("needle-yinyang");
                        return None;
                    };
                    // The element carries no mouse listeners: no clicks,
                    // no hover — events pass through to the chat behind.
                    let mut root = div().relative().size_full();
                    let layers = needle_layers(drawn, drawn_b, number, window);
                    // The marker the tests read: the box the needle sits in,
                    // written from the element's own bounds in its prepaint —
                    // not by hand from the gauge's bounds, which would say
                    // where the needle should be, not where it is. Written
                    // every frame the sibling draws, removed when it does
                    // not, so exactly one of "needle" and "gauge-needle" is
                    // present per frame.
                    let needle_marker = probe.clone();
                    root = root.child(
                        div()
                            .absolute()
                            .top(gauge.origin.y)
                            .left(gauge.origin.x)
                            .on_prepaint(move |bounds, _, _| {
                                needle_marker.borrow_mut().insert("needle".into(), bounds);
                            })
                            .child(layers),
                    );
                    // The yin-yang symbol over the title-bar cell: only
                    // while the cell draws — exactly two cards — and the
                    // halves are not apart. The cell's bounds ride the
                    // probe map ChatView's cell writes in its prepaint;
                    // with no bounds there, or apart, the sibling draws no
                    // symbol and ChatView's is the one seen — and the
                    // marker goes away with it. The symbol is the same
                    // opaque disc ChatView paints over its own, one shared
                    // function — no hole, no flicker.
                    let cell = probe.borrow().get("gpu-yinyang").copied();
                    if !yin_apart {
                        if let (Some((c1, c2)), Some(cell)) = (yin_cards, cell) {
                            // The marker the tests read: the symbol's own
                            // bounds, written in its prepaint — the cell's
                            // position when the root is laid out right.
                            let sym_marker = probe.clone();
                            let sym = div()
                                .absolute()
                                .top(cell.origin.y)
                                .left(cell.origin.x)
                                .w(px(super::yinyang::CELL_W))
                                .h(theme::TITLE_H)
                                .on_prepaint(move |bounds, _, _| {
                                    sym_marker.borrow_mut().insert("needle-yinyang".into(), bounds);
                                })
                                .child(
                                    canvas(
                                        move |_, _, _| {},
                                        move |bounds, _state, window, _| {
                                            super::yinyang::paint_symbol(
                                                window,
                                                bounds.origin,
                                                yin_angle,
                                                false,
                                                &c1,
                                                &c2,
                                            );
                                        },
                                    )
                                    .size_full(),
                                );
                            root = root.child(sym);
                        } else {
                            probe.borrow_mut().remove("needle-yinyang");
                        }
                    } else {
                        probe.borrow_mut().remove("needle-yinyang");
                    }
                    // The window's own size and origin: the children are
                    // placed in window coordinates — the gauge's and the
                    // cell's bounds from the probe map — so the root fills
                    // the window and is prepainted at its origin (0, 0).
                    // Laying it out and prepainting it at the canvas's own
                    // bounds shifts every child one window down, because
                    // the chat behind is full size and the canvas sits
                    // below it.
                    let viewport = window.viewport_size();
                    let mut root = root.into_any_element();
                    root.layout_as_root(
                        size(
                            AvailableSpace::Definite(viewport.width),
                            AvailableSpace::Definite(viewport.height),
                        ),
                        window,
                        cx,
                    );
                    root.prepaint_at(point(px(0.), px(0.)), window, cx);
                    Some(root)
                },
                move |_bounds, state, window, cx| {
                    if let Some(mut el) = state {
                        el.paint(window, cx);
                    }
                },
            ))
    }
}

/// The needle, the rate number and the hub cap — gauge.rs layers 3, 4 and
/// 6 — in the gauge's 200 x 200 local coordinates, the geometry gauge.rs
/// builds. The caller lays them out and prepaints them at the gauge's
/// origin; ChatView draws the face, the average mark and the odometer.
fn needle_layers(drawn: f32, drawn_b: Option<f32>, number: Option<u32>, window: &Window) -> AnyElement {
    // Layer 3: the needle's polygon, as gauge.rs builds it — offsets from
    // the centre, rotated by the drawn value's angle, y down. The dock
    // task: during a two-agent turn a second needle of the same shape
    // rides over the first — A in the gauge needle's red, B in the second
    // agent's blue grey, [`theme::pair_needle_colors`], the one shared
    // source; `drawn_b` None keeps today's single needle in the gauge
    // needle's colour.
    let (needle_color, needle_b_color) = theme::pair_needle_colors();
    let needle_polygon =
        gauge::rotated_polygon(&gauge::NEEDLE_POLYGON, gauge::needle_angle(drawn));
    let needle_b_polygon =
        drawn_b.map(|x| gauge::rotated_polygon(&gauge::NEEDLE_POLYGON, gauge::needle_angle(x)));
    let needle_el = canvas(
        move |_, _, _| {},
        move |bounds, _state, window, _| {
            gauge::fill_polygon(window, &needle_polygon, bounds.origin, needle_color);
            if let Some(pts) = &needle_b_polygon {
                gauge::fill_polygon(window, pts, bounds.origin, needle_b_color);
            }
        },
    )
    .absolute()
    .top(px(0.))
    .left(px(0.))
    .w(px(200.))
    .h(px(200.));

    // Layer 4: the rate, bold 22 px, centred on x=100, baseline y=130 —
    // gauge.rs places it with [`gauge::text_baseline`]; the number is the
    // real rate with a live rate, the needle's `x` rounded without one,
    // "—" with no rate yet.
    let ts = window.text_system();
    let mut rate_font = font(theme::DOSSIS_FAMILY);
    rate_font.weight = FontWeight::BOLD;
    let rate_lh = px(30.);
    let rate_font_id = ts.resolve_font(&rate_font);
    let rate_baseline = gauge::text_baseline(
        f32::from(ts.ascent(rate_font_id, px(22.))),
        f32::from(ts.descent(rate_font_id, px(22.))),
        f32::from(rate_lh),
    );
    let rate_top = px(130.0 - rate_baseline);
    let rate_str = number
        .map(|n| n.to_string())
        .unwrap_or_else(|| "\u{2014}".to_string());
    let rate_el = div()
        .absolute()
        .top(rate_top)
        .left(px(0.))
        .w(px(200.))
        .h(rate_lh)
        .text_center()
        .whitespace_nowrap()
        .font_family(theme::DOSSIS_FAMILY)
        .font_weight(FontWeight::BOLD)
        .text_size(px(22.))
        .line_height(rate_lh)
        .text_color(theme::gauge_text())
        .child(rate_str);

    // Layer 6: the hub cap, 24 x 24 at (88, 88), over the needle's pivot.
    let cap_el = img("gauge_cap.png")
        .absolute()
        .top(px(88.))
        .left(px(88.))
        .w(px(24.))
        .h(px(24.));

    div()
        .relative()
        .w(px(200.))
        .h(px(200.))
        .child(needle_el)
        .child(rate_el)
        .child(cap_el)
        .into_any_element()
}