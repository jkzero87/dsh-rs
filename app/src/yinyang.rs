//! The yin-yang title-bar cell (Juan 2026-12-28): the two GPU cells become
//! one cell — a taijitu whose two halves are the two cards. Drawn with a
//! canvas and filled polygons, as [`crate::gauge`] does; it reuses
//! [`gauge::fill_polygon`], [`gauge::rotate_point`] and the canvas
//! approach. The ring and the texts never turn; only the symbol turns, one
//! turn every [`TURN_PERIOD`], and only while a turn runs — the time comes
//! from the needle tick (main.rs), never from a timer of its own.

use super::*;
use title_status::GpuCard;

/// The cell's width: the same total width as the two 200 px GPU cells, so
/// the width sums in title_bar.rs do not change.
pub const CELL_W: f32 = 400.0;
/// The cell's height: the title bar's height.
pub const CELL_H: f32 = 62.0;
/// The symbol's centre inside the cell.
pub const CX: f32 = 200.0;
pub const CY: f32 = 31.0;

/// The memory ring: centre-line radius 26.5, 4 px thick.
const RING_R: f32 = 26.5;
const R_OUT: f32 = RING_R + 2.0;
const R_IN: f32 = RING_R - 2.0;
/// The free space between the two halves at the top and the bottom: about
/// 3 px of arc, so each half stops 1.5 px short of the top and the bottom.
const GAP: f32 = (1.5 / RING_R).to_degrees();

/// The symbol's radius; the heads have radius 10, the eyes radius 3.6.
const SYM_R: f32 = 20.0;
const HEAD_R: f32 = 10.0;
const EYE_R: f32 = 3.6;

/// One turn every 9 seconds (Juan 2026-12-28).
pub const TURN_PERIOD: Duration = Duration::from_secs(9);

/// The memory ring's fill fraction for a card: `used / total`, clamped to
/// 0..1 (0 when the total is 0). The fill starts at the bottom and climbs
/// to the top by this fraction of its half.
pub fn ring_fill_fraction(used_mb: u32, total_mb: u32) -> f32 {
    if total_mb == 0 {
        return 0.0;
    }
    (used_mb as f32 / total_mb as f32).clamp(0.0, 1.0)
}

/// Whether a card is hot: at or above 80 degrees. The eye turns and the
/// temperature text takes [`theme::nn_gpu_hot`].
pub fn is_hot(temp_c: u32) -> bool {
    temp_c >= 80
}

/// The two agents' colours of the whole window — A first, B second — from
/// the one shared source [`theme::pair_needle_colors`]: the ring fills and
/// the card names in this cell, and the chat headers in
/// [`crate::transcript`].
pub(crate) fn agent_pair_colors() -> (Hsla, Hsla) {
    theme::pair_needle_colors()
}

/// Advances the symbol's angle (degrees, clockwise) by `elapsed` while a
/// turn runs and motion is on; it stays where it is otherwise — when the
/// work stops, and under [`App::reduce_motion`]. One turn every
/// [`TURN_PERIOD`].
pub fn advance_angle(angle: f32, elapsed: Duration, running: bool, motion: bool) -> f32 {
    if !running || !motion {
        return angle;
    }
    let delta = elapsed.as_secs_f32() / TURN_PERIOD.as_secs_f32() * 360.0;
    (angle + delta) % 360.0
}

/// A point at `angle_deg` (0 up, positive clockwise, y down) and radius `r`
/// around `(cx, cy)`, in cell-local coordinates.
fn polar(cx: f32, cy: f32, r: f32, angle_deg: f32) -> Point<Pixels> {
    let a = angle_deg.to_radians();
    point(px(cx + r * a.sin()), px(cy - r * a.cos()))
}

/// An annular sector (a ring segment) from `a0` to `a1` degrees, as a
/// closed polygon of cell-local points.
fn ring_sector(cx: f32, cy: f32, r_in: f32, r_out: f32, a0: f32, a1: f32) -> Vec<Point<Pixels>> {
    let steps = 48usize;
    let mut pts = Vec::with_capacity(2 * (steps + 1));
    for i in 0..=steps {
        let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
        pts.push(polar(cx, cy, r_out, a));
    }
    for i in (0..=steps).rev() {
        let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
        pts.push(polar(cx, cy, r_in, a));
    }
    pts
}

/// The cubic Bézier point at `t` for the control points given.
fn cubic(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), p3: (f32, f32), t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    (
        u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0,
        u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1,
    )
}

/// The dividing curve's control points: from (236,0), controls (236,34)
/// and (164,28), to (164,62).
const CURVE: ((f32, f32), (f32, f32), (f32, f32), (f32, f32)) = (
    (236.0, 0.0),
    (236.0, 34.0),
    (164.0, 28.0),
    (164.0, 62.0),
);

/// The curve sampled as cell-local points, `steps` segments.
fn curve_points(steps: usize) -> Vec<(f32, f32)> {
    let (p0, p1, p2, p3) = CURVE;
    (0..=steps)
        .map(|i| cubic(p0, p1, p2, p3, i as f32 / steps as f32))
        .collect()
}

/// The left background region: the top edge, the curve, the bottom edge.
fn bg_left() -> Vec<Point<Pixels>> {
    let mut pts = vec![point(px(0.0), px(0.0))];
    pts.extend(curve_points(32).into_iter().map(|(x, y)| point(px(x), px(y))));
    pts.push(point(px(0.0), px(CELL_H)));
    pts
}

/// The right background region: the curve, the top edge, the right edge,
/// the bottom edge.
fn bg_right() -> Vec<Point<Pixels>> {
    let mut pts = vec![point(px(CELL_W), px(0.0)), point(px(CELL_W), px(CELL_H))];
    let curve = curve_points(32);
    pts.extend(curve.iter().rev().map(|&(x, y)| point(px(x), px(y))));
    pts
}

/// Appends an arc of radius `r` around `(cx, cy)` (offsets from the symbol
/// centre) from `a0` to `a1` degrees to `pts`.
fn arc_pts(pts: &mut Vec<(f32, f32)>, cx: f32, cy: f32, r: f32, a0: f32, a1: f32, steps: usize) {
    for i in 0..=steps {
        let a = (a0 + (a1 - a0) * (i as f32 / steps as f32)).to_radians();
        pts.push((cx + r * a.sin(), cy - r * a.cos()));
    }
}

/// The white half (Prime): the big circle's left arc plus the S-curve. The
/// head is on top (the white head, centred (0,-10), bulging right); the
/// black head (centred (0,+10), bulging left) is cut out. Offsets from the
/// symbol centre.
fn white_half() -> Vec<(f32, f32)> {
    let mut pts = Vec::new();
    // Left arc: T(0,-20) -> left(-20,0) -> B(0,20); angles 0 -> -180.
    arc_pts(&mut pts, 0.0, 0.0, SYM_R, 0.0, -180.0, 48);
    // Lower semicircle (black head, bulging left): B -> (-10,10) -> O.
    arc_pts(&mut pts, 0.0, HEAD_R, HEAD_R, 180.0, 360.0, 24);
    // Upper semicircle (white head, bulging right): O -> (10,-10) -> T.
    arc_pts(&mut pts, 0.0, -HEAD_R, HEAD_R, 180.0, 0.0, 24);
    pts
}

/// The black half (Dual): the big circle's right arc plus the same
/// S-curve. The head is at the bottom. Offsets from the symbol centre.
fn black_half() -> Vec<(f32, f32)> {
    let mut pts = Vec::new();
    // Right arc: T(0,-20) -> right(20,0) -> B(0,20); angles 0 -> 180.
    arc_pts(&mut pts, 0.0, 0.0, SYM_R, 0.0, 180.0, 48);
    // Lower semicircle (black head, bulging left): B -> (-10,10) -> O.
    arc_pts(&mut pts, 0.0, HEAD_R, HEAD_R, 180.0, 360.0, 24);
    // Upper semicircle (white head, bulging right): O -> (10,-10) -> T.
    arc_pts(&mut pts, 0.0, -HEAD_R, HEAD_R, 180.0, 0.0, 24);
    pts
}

/// A circle of radius `r` centred at the offset `(cx, cy)`, as offsets from
/// the symbol centre.
fn circle_pts(cx: f32, cy: f32, r: f32) -> Vec<(f32, f32)> {
    let mut pts = Vec::new();
    arc_pts(&mut pts, cx, cy, r, 0.0, 360.0, 24);
    pts
}

/// Turns the symbol offsets by `angle` (clockwise) and places them in
/// cell-local coordinates, shifted `dx` px along x (the apart split).
fn symbol_pts(offsets: &[(f32, f32)], angle: f32, dx: f32) -> Vec<Point<Pixels>> {
    offsets
        .iter()
        .map(|&(x, y)| {
            let (rx, ry) = gauge::rotate_point(x, y, angle);
            point(px(CX + dx + rx), px(CY + ry))
        })
        .collect()
}

/// Strokes the polygon `pts` (cell-local) with a `width` px line of
/// `color`, in window space.
fn stroke_polygon(
    window: &mut Window,
    pts: &[Point<Pixels>],
    origin: Point<Pixels>,
    width: f32,
    color: Hsla,
) {
    let ox = f32::from(origin.x);
    let oy = f32::from(origin.y);
    let mut builder = PathBuilder::stroke(px(width));
    for (i, p) in pts.iter().enumerate() {
        let wp = point(px(ox + f32::from(p.x)), px(oy + f32::from(p.y)));
        if i == 0 {
            builder.move_to(wp);
        } else {
            builder.line_to(wp);
        }
    }
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Strokes the dividing curve (1 px #5B3A6B) in window space.
fn stroke_curve(window: &mut Window, origin: Point<Pixels>) {
    let ox = f32::from(origin.x);
    let oy = f32::from(origin.y);
    let (p0, p1, p2, p3) = CURVE;
    let mut builder = PathBuilder::stroke(px(1.0));
    builder.move_to(point(px(ox + p0.0), px(oy + p0.1)));
    builder.cubic_bezier_to(
        point(px(ox + p3.0), px(oy + p3.1)),
        point(px(ox + p1.0), px(oy + p1.1)),
        point(px(ox + p2.0), px(oy + p2.1)),
    );
    if let Ok(path) = builder.build() {
        window.paint_path(path, Hsla::from(rgb(0x5B3A6B)));
    }
}

/// The symbol that turns — the two halves, their 1 px outlines and the
/// eyes — in window space at `origin`. Apart splits the halves 4 px and the
/// symbol stays still at angle 0. [`paint`] calls it for ChatView's cell,
/// and the needle's own view (needle_view.rs) calls it over the same cell
/// while it is on top — one function, so both paint the same shape at the
/// same angle.
pub(crate) fn paint_symbol(
    window: &mut Window,
    origin: Point<Pixels>,
    angle: f32,
    apart: bool,
    c1: &GpuCard,
    c2: &GpuCard,
) {
    // Apart: the white half 4 px left, the black 4 px right, and the symbol
    // stays still at angle 0.
    let (dx1, dx2, sym_angle) = if apart {
        (-4.0, 4.0, 0.0)
    } else {
        (0.0, 0.0, angle)
    };
    let white = white_half();
    let black = black_half();
    gauge::fill_polygon(window, &symbol_pts(&white, sym_angle, dx1), origin, Hsla::from(rgb(0xF2F6F7)));
    gauge::fill_polygon(window, &symbol_pts(&black, sym_angle, dx2), origin, Hsla::from(rgb(0x050607)));
    // The 1 px #F2F6F7 outline on both halves.
    stroke_polygon(window, &symbol_pts(&white, sym_angle, dx1), origin, 1.0, Hsla::from(rgb(0xF2F6F7)));
    stroke_polygon(window, &symbol_pts(&black, sym_angle, dx2), origin, 1.0, Hsla::from(rgb(0xF2F6F7)));
    // The eyes: black in the white half, white in the black half; hot turns
    // them #E07A00 (white half) or #FFB347 (black half).
    let eye1 = if is_hot(c1.temp_c) {
        Hsla::from(rgb(0xE07A00))
    } else {
        Hsla::from(rgb(0x050607))
    };
    let eye2 = if is_hot(c2.temp_c) {
        Hsla::from(rgb(0xFFB347))
    } else {
        Hsla::from(rgb(0xF2F6F7))
    };
    gauge::fill_polygon(
        window,
        &symbol_pts(&circle_pts(0.0, -HEAD_R, EYE_R), sym_angle, dx1),
        origin,
        eye1,
    );
    gauge::fill_polygon(
        window,
        &symbol_pts(&circle_pts(0.0, HEAD_R, EYE_R), sym_angle, dx2),
        origin,
        eye2,
    );
}

/// Paints the whole cell — background, ring and symbol — in window space.
fn paint(window: &mut Window, origin: Point<Pixels>, angle: f32, apart: bool, c1: &GpuCard, c2: &GpuCard) {
    // 1. The background: left #1C0709, right #12161A, the 1 px curve.
    gauge::fill_polygon(window, &bg_left(), origin, Hsla::from(rgb(0x1C0709)));
    gauge::fill_polygon(window, &bg_right(), origin, Hsla::from(rgb(0x12161A)));
    stroke_curve(window, origin);

    // 2. The memory ring. Apart: the left ring 4 px left, the right 4 px
    //    right. Each fill starts at the bottom and climbs to the top. The
    //    fills take the two agents' colours, one per agent.
    let (agent_a, agent_b) = agent_pair_colors();
    let (lcx, rcx) = if apart {
        (CX - 4.0, CX + 4.0)
    } else {
        (CX, CX)
    };
    let f1 = ring_fill_fraction(c1.used_mb, c1.total_mb);
    let left_track = (180.0 + GAP, 360.0 - GAP);
    gauge::fill_polygon(
        window,
        &ring_sector(lcx, CY, R_IN, R_OUT, left_track.0, left_track.1),
        origin,
        Hsla::from(rgb(0x4A1216)),
    );
    if f1 > 0.0 {
        let span = left_track.1 - left_track.0;
        gauge::fill_polygon(
            window,
            &ring_sector(lcx, CY, R_IN, R_OUT, left_track.0, left_track.0 + f1 * span),
            origin,
            agent_a,
        );
    }
    let f2 = ring_fill_fraction(c2.used_mb, c2.total_mb);
    let right_track = (GAP, 180.0 - GAP);
    gauge::fill_polygon(
        window,
        &ring_sector(rcx, CY, R_IN, R_OUT, right_track.0, right_track.1),
        origin,
        Hsla::from(rgb(0x2E3438)),
    );
    if f2 > 0.0 {
        let span = right_track.1 - right_track.0;
        gauge::fill_polygon(
            window,
            &ring_sector(rcx, CY, R_IN, R_OUT, right_track.1 - f2 * span, right_track.1),
            origin,
            agent_b,
        );
    }

    // 3. The symbol — the shared function, the same one the needle's own
    //    view paints over this cell while it is on top.
    paint_symbol(window, origin, angle, apart, c1, c2);
}

/// One line of the cell's text: a left part and a right part, pushed apart.
fn text_row(left: Div, right: Div) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .whitespace_nowrap()
        .child(left)
        .child(right)
}

/// The yin-yang cell (Juan 2026-12-28): 400 x TITLE_H, one cell replacing
/// the two GPU cells. The canvas draws the background, the ring and the
/// symbol; the two text blocks sit over it.
pub fn yinyang_cell(
    card1: &GpuCard,
    card2: &GpuCard,
    angle: f32,
    apart: bool,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> gpui::Stateful<Div> {
    // The text values, read from the cards before they move into the canvas
    // closure.
    let temp1 = if is_hot(card1.temp_c) {
        theme::nn_gpu_hot()
    } else {
        theme::nn_ink()
    };
    let temp2 = if is_hot(card2.temp_c) {
        theme::nn_gpu_hot()
    } else {
        theme::nn_ink()
    };
    let temp1_str = format!("{}°", card1.temp_c);
    let temp2_str = format!("{}°", card2.temp_c);
    let used1 = format!("{:.1}", f64::from(card1.used_mb) / 1024.0);
    let used2 = format!("{:.1}", f64::from(card2.used_mb) / 1024.0);
    let total1 = format!("{:.0}", f64::from(card1.total_mb) / 1024.0);
    let total2 = format!("{:.0}", f64::from(card2.total_mb) / 1024.0);
    let (agent_a, agent_b) = agent_pair_colors();

    let c1 = card1.clone();
    let c2 = card2.clone();
    let canvas_el = canvas(
        move |_, _, _| {},
        move |bounds, _state, window, _| {
            paint(window, bounds.origin, angle, apart, &c1, &c2);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .w(px(CELL_W))
    .h(theme::TITLE_H);

    let left_block = div()
        .absolute()
        .left(px(16.))
        .top_0()
        .h_full()
        .w(px(138.))
        .flex()
        .flex_col()
        .justify_center()
        .child(text_row(
            div()
                .text_size(px(16.))
                .text_color(agent_a)
                .child("Prime"),
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::BOLD)
                .text_color(temp1)
                .child(temp1_str),
        ))
        .child(text_row(
            div()
                .text_size(px(21.))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::nn_ink())
                .child(used1),
            div()
                .text_size(px(16.))
                .text_color(Hsla::from(rgb(0xB8C0C4)))
                .child(format!("of {total1} GB")),
        ));

    let right_block = div()
        .absolute()
        .left(px(246.))
        .top_0()
        .h_full()
        .w(px(138.))
        .flex()
        .flex_col()
        .justify_center()
        .child(text_row(
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::BOLD)
                .text_color(temp2)
                .child(temp2_str),
            div()
                .text_size(px(16.))
                .text_color(agent_b)
                .child("Dual"),
        ))
        .child(text_row(
            div()
                .text_size(px(21.))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::nn_ink())
                .child(used2),
            div()
                .text_size(px(16.))
                .text_color(Hsla::from(rgb(0xB8C0C4)))
                .child(format!("of {total2} GB")),
        ));

    div()
        .id("gpu-yinyang")
        .flex_shrink_0()
        .relative()
        .w(px(CELL_W))
        .h(theme::TITLE_H)
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("gpu-yinyang".into(), bounds);
            }
        })
        .child(canvas_el)
        .child(left_block)
        .child(right_block)
}

#[cfg(test)]
mod tests {
    // Explicit imports, no glob: yinyang.rs's `use super::*;` pulls gpui,
    // whose `test` macro would shadow the built-in `#[test]` (the note at
    // the top of layout_test.rs).
    use super::{advance_angle, agent_pair_colors, is_hot, ring_fill_fraction};
    use crate::theme;
    use std::time::Duration;

    /// The ring fill for 0, half and full memory.
    #[test]
    fn the_ring_fill_follows_the_memory() {
        assert_eq!(ring_fill_fraction(0, 16_384), 0.0, "0 used fills nothing");
        assert_eq!(
            ring_fill_fraction(8_192, 16_384),
            0.5,
            "half used fills half"
        );
        assert_eq!(
            ring_fill_fraction(16_384, 16_384),
            1.0,
            "full used fills the whole half"
        );
        assert_eq!(ring_fill_fraction(5, 0), 0.0, "no total fills nothing");
    }

    /// The hot limit at 79 and 80.
    #[test]
    fn the_hot_limit_is_80() {
        assert!(!is_hot(79), "79 is not hot");
        assert!(is_hot(80), "80 is hot");
    }

    /// The angle: it advances while a turn runs, stays when it stops, stays
    /// under reduce motion.
    #[test]
    fn the_symbol_angle_turns_only_while_a_turn_runs() {
        let one_second = Duration::from_secs(1);
        // One turn every 9 seconds: one second is 40 degrees.
        assert_eq!(
            advance_angle(0.0, one_second, true, true),
            40.0,
            "a running turn advances the angle"
        );
        // It stops where it is when the work ends.
        assert_eq!(
            advance_angle(45.0, one_second, false, true),
            45.0,
            "a stopped turn keeps its angle"
        );
        // It does not turn under reduce motion.
        assert_eq!(
            advance_angle(45.0, one_second, true, false),
            45.0,
            "reduce motion keeps the angle"
        );
    }

    /// The ring fills, the card names and the chat headers all take their
    /// colours through [`agent_pair_colors`], the one shared function: it is
    /// exactly [`theme::pair_needle_colors`].
    #[test]
    fn the_agent_colours_are_the_pair_needle_colours() {
        let (a, b) = agent_pair_colors();
        let (needle_a, needle_b) = theme::pair_needle_colors();
        assert_eq!(
            format!("{a:?}"),
            format!("{needle_a:?}"),
            "A takes the pair needle's colour"
        );
        assert_eq!(
            format!("{b:?}"),
            format!("{needle_b:?}"),
            "B takes the pair needle's colour"
        );
    }
}