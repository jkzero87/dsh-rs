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
//! and the hub cap — gauge.rs layers 3, 4 and 6. The face, the average
//! mark and the odometer stay in ChatView's gauge; the sibling paints
//! after it, so the look and the order hold: average mark, needle, number,
//! cap.
//!
//! Position: the gauge's bounds ride the probe map ChatView's gauge writes
//! in its prepaint. The sibling reads them inside its canvas's prepaint
//! callback — the callback runs in the prepaint phase, after ChatView's
//! prepaint has written the bounds; the sibling's own render runs earlier,
//! in the layout phase, so it must not read them there. There the element
//! is laid out with `layout_as_root` and `prepaint_at` at the gauge's
//! origin. It carries no mouse listeners: no clicks, no hover.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::{gauge, theme, ChatView};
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
    /// The rate number under the needle — with a live rate the real
    /// rate, without one the needle's `x` rounded; throttled by
    /// ChatView; `None` reads "—" with no rate yet.
    pub(crate) number: Option<u32>,
    /// The tremble's amplitude, from the live rate; 0 without one or
    /// under reduced motion.
    pub(crate) tremble_amp: f32,
    /// The tremble's clock, `t` in seconds, from ChatView's epoch.
    pub(crate) tremble_t: f32,
    /// The probe map ChatView's gauge writes the `"speed-gauge"` bounds
    /// into — the place the sibling takes its position from.
    pub(crate) probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
}

impl NeedleView {
    pub fn new(probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>) -> Self {
        Self {
            on_top: false,
            x: 0.0,
            number: None,
            tremble_amp: 0.0,
            tremble_t: 0.0,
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
                    let (on_top, drawn, number) = {
                        let n = needle.read(cx);
                        (
                            n.on_top,
                            n.x + gauge::tremble(n.tremble_t, n.tremble_amp),
                            n.number,
                        )
                    };
                    // Off the top, or with no gauge to sit on: nothing —
                    // and the marker the tests read goes away, so no frame
                    // carries two needles or none.
                    if !on_top {
                        probe.borrow_mut().remove("needle");
                        return None;
                    }
                    // The borrow ends before the `else` below, which writes
                    // the map.
                    let gauge = probe.borrow().get("speed-gauge").copied();
                    let Some(gauge) = gauge else {
                        probe.borrow_mut().remove("needle");
                        return None;
                    };
                    // The element carries no mouse listeners: no clicks,
                    // no hover — events pass through to the chat behind.
                    let mut el = needle_layers(drawn, number, window);
                    el.layout_as_root(
                        size(
                            AvailableSpace::Definite(px(200.)),
                            AvailableSpace::Definite(px(200.)),
                        ),
                        window,
                        cx,
                    );
                    el.prepaint_at(gauge.origin, window, cx);
                    // The marker the tests read: the box the needle sits
                    // in — the gauge's bounds. Written every frame the
                    // sibling draws, removed when it does not, so exactly
                    // one of "needle" and "gauge-needle" is present per
                    // frame.
                    probe.borrow_mut().insert(
                        "needle".into(),
                        Bounds::new(gauge.origin, size(px(200.), px(200.))),
                    );
                    Some(el)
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
fn needle_layers(drawn: f32, number: Option<u32>, window: &Window) -> AnyElement {
    // Layer 3: the needle's polygon, as gauge.rs builds it — offsets from
    // the centre, rotated by the drawn value's angle, y down.
    let needle_polygon = gauge::rotated_polygon(
        &[(0.0, -76.0), (3.0, 0.0), (2.0, 9.0), (-2.0, 9.0), (-3.0, 0.0)],
        gauge::needle_angle(drawn),
    );
    let needle_el = canvas(
        move |_, _, _| {},
        move |bounds, _state, window, _| {
            gauge::fill_polygon(
                window,
                &needle_polygon,
                bounds.origin,
                theme::gauge_needle(),
            );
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