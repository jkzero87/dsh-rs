//! New dock step 2/3: the SPEED gauge.
//!
//! The wide dock's SPEED cell draws a 200 x 200 gauge instead of the three
//! rows the narrow dock (under 700 px) keeps. This module holds the gauge's
//! geometry — the needle angle and the point rotation — and the gauge
//! element itself. The dial face, the "tok/s" label and the six odometer
//! boxes live in the embedded `gauge_face.png`; the needle and the average
//! mark are drawn here with a canvas, `PathBuilder::fill()` and
//! `window.paint_path`. The hub is the embedded `gauge_cap.png`.

use super::*;

/// The needle's angle for a rate, in degrees:
/// `-135.0 + 270.0 * rate.clamp(0.0, 400.0) / 400.0`. 0 degrees points up
/// and positive turns clockwise, so rate 0 rests at -135 (the dial's 0 mark,
/// lower left), rate 200 points up (0) and rate 400 at +135.
pub fn needle_angle(rate: f32) -> f32 {
    -135.0 + 270.0 * rate.clamp(0.0, 400.0) / 400.0
}

/// The dock task: the two open agents' needle angles during a two-agent
/// turn — (A's, B's), each its own agent's rate mapped by [`needle_angle`],
/// so each needle moves at the speed of its own agent.
#[cfg(test)]
pub fn pair_needle_angles(rate_a: f32, rate_b: f32) -> (f32, f32) {
    (needle_angle(rate_a), needle_angle(rate_b))
}

/// The dock task: the gauge's centre number during a two-agent turn — the
/// sum of the two agents' rates that stream, rounded; `None` when neither
/// streams (the number reads "—"). An agent with no live rate adds
/// nothing.
pub fn pair_number(live_a: Option<f32>, live_b: Option<f32>) -> Option<u32> {
    let mut total = 0.0f32;
    let mut any = false;
    for live in [live_a, live_b] {
        if let Some(rate) = live {
            total += rate;
            any = true;
        }
    }
    any.then(|| total.round().max(0.0) as u32)
}

/// The 2026-12-26 task: the SPEED needle's spring — the analog needle.
/// `x` is the needle's position in tok/s, `v` its speed. The mode picks
/// the spring's figures: Writing (a live rate) W = 5.0, Z = 0.95, the
/// same going up and going down; Rest (no live rate) W = 1.9, Z = 0.95;
/// Sweep (the ignition sweep) W = 12.0, Z = 0.55, as today.
/// [`Needle::advance`] integrates the real elapsed time in sub-steps, so
/// the motion looks the same at 60, 145 and 165 Hz. The needle trembles
/// while the model writes — the tremble lives in [`tremble`], added only
/// when drawing, never to `x`.
pub struct Needle {
    pub x: f32,
    pub v: f32,
}

/// The 2026-12-26 task: the needle's spring mode — what the needle does
/// picks the spring's figures, which [`Needle::advance`] takes besides
/// the target and the elapsed time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeedleMode {
    /// Writing — there is a live rate: W = 5.0, Z = 0.95, the same going
    /// up and going down.
    Writing,
    /// Rest — no live rate: the needle falls to its target. W = 1.9,
    /// Z = 0.95.
    Rest,
    /// Sweep — the ignition sweep: W = 12.0, Z = 0.55, as today.
    Sweep,
}

impl Needle {
    pub fn new() -> Self {
        Self { x: 0.0, v: 0.0 }
    }

    /// Advances the needle toward `target` by `elapsed` — at most 50 ms
    /// per call — in sub-steps of at most 1/240 s, so the motion is the
    /// same whatever the frame rate:
    /// `v += (W*W*(target - x) - 2*Z*W*v) * h; x += v * h`, with the
    /// mode's figures — Writing: W = 5.0, Z = 0.95; Rest: W = 1.9,
    /// Z = 0.95; Sweep: W = 12.0, Z = 0.55. Under 0: `x = 0, v =
    /// -0.25*v`; over 412: `x = 412, v = -0.25*v`.
    pub fn advance(&mut self, target: f32, elapsed: Duration, mode: NeedleMode) {
        let (w, z) = match mode {
            NeedleMode::Writing => (5.0, 0.95),
            NeedleMode::Rest => (1.9, 0.95),
            NeedleMode::Sweep => (12.0, 0.55),
        };
        const SUB_STEP: f32 = 1.0 / 240.0;
        let mut rest = elapsed.min(Duration::from_millis(50)).as_secs_f32();
        while rest > 0.0 {
            let h = rest.min(SUB_STEP);
            self.v += (w * w * (target - self.x) - 2.0 * z * w * self.v) * h;
            self.x += self.v * h;
            if self.x < 0.0 {
                self.x = 0.0;
                self.v *= -0.25;
            } else if self.x > 412.0 {
                self.x = 412.0;
                self.v *= -0.25;
            }
            rest -= h;
        }
    }
}

/// The 2026-12-26 task: the tremble — added only when drawing, never to
/// the needle's `x`: `A * (0.6*sin(2*PI*3.1*t) + 0.4*sin(2*PI*7.3*t +
/// 1.0))`, `t` in seconds. The amplitude `A` comes from
/// [`tremble_amplitude`]; at its most (1.6) the tremble never moves the
/// drawn value more than 1.6.
pub fn tremble(t: f32, amplitude: f32) -> f32 {
    let two_pi = 2.0 * std::f32::consts::PI;
    amplitude * (0.6 * (two_pi * 3.1 * t).sin() + 0.4 * (two_pi * 7.3 * t + 1.0).sin())
}

/// The tremble's amplitude in tok/s: 1.6 while there is a live rate, 0
/// without one — also while a turn runs (the 2026-12-26 task: the tremble
/// only while the model is writing).
pub fn tremble_amplitude(live: Option<f32>) -> f32 {
    if live.is_some() {
        1.6
    } else {
        0.0
    }
}

/// Turns a point `(x, y)` given from the centre, y down, by `angle_deg`
/// (0 up, positive clockwise): `(x * cos - y * sin, x * sin + y * cos)`.
pub fn rotate_point(x: f32, y: f32, angle_deg: f32) -> (f32, f32) {
    let a = angle_deg.to_radians();
    (x * a.cos() - y * a.sin(), x * a.sin() + y * a.cos())
}

/// The odometer text: the last 6 digits of `tokens_written`, padded with
/// zeros. 1024 reads "001024", 12345678 reads "345678".
pub fn odometer_text(tokens_written: u64) -> String {
    format!("{:06}", tokens_written % 1_000_000)
}

/// Whether the odometer's digit `k` (0 is the leftmost, the most
/// significant of the six) is one of the thousands — the first three
/// digits. The gauge paints the thousands in the app's cyan
/// ([`crate::theme::gauge_thousands`]) and the last three in
/// [`crate::theme::gauge_text`]; this is the single source both the gauge
/// and the test read.
pub fn is_thousands_digit(k: usize) -> bool {
    k < 3
}

/// The top of a text box whose baseline must land on a given y: gpui
/// reports a negative descent for the dock's fonts, so `TextSystem::
/// baseline_offset` (which subtracts the descent) reads too much and the
/// text lands too high. This takes the descent's absolute value instead:
/// half the slack above and below the glyphs, plus the ascent.
pub fn text_baseline(ascent: f32, descent: f32, line_height: f32) -> f32 {
    (line_height - ascent - descent.abs()) / 2.0 + ascent
}

/// The gauge's centre within its 200 x 200 box.
const CENTRE: f32 = 100.0;

/// The dock task: the needle's polygon — offsets from the centre, y down.
/// The second needle of a two-agent turn is the same shape, drawn through
/// [`rotated_polygon`] like the first.
pub(crate) const NEEDLE_POLYGON: [(f32, f32); 5] =
    [(0.0, -76.0), (3.0, 0.0), (2.0, 9.0), (-2.0, 9.0), (-3.0, 0.0)];

/// Rotates the polygon `pts` (offsets from the centre, y down) by
/// `angle_deg` and places it in the gauge's 200 x 200 local coordinates
/// (the centre at (100, 100)).
pub(crate) fn rotated_polygon(pts: &[(f32, f32)], angle_deg: f32) -> Vec<Point<Pixels>> {
    pts.iter()
        .map(|&(x, y)| {
            let (rx, ry) = rotate_point(x, y, angle_deg);
            point(px(CENTRE + rx), px(CENTRE + ry))
        })
        .collect()
}

/// Fills the polygon `pts` (gauge-local coordinates) with `color`, turning
/// every point into window space by adding the canvas's `origin`. gpui
/// paints in window space, so the gauge's local points must be offset by
/// the element's position.
pub(crate) fn fill_polygon(
    window: &mut Window,
    pts: &[Point<Pixels>],
    origin: Point<Pixels>,
    color: Hsla,
) {
    let ox = f32::from(origin.x);
    let oy = f32::from(origin.y);
    let mut builder = PathBuilder::fill();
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

/// The gauge element: a relative 200 x 200 box, centre (100, 100), with the
/// layers the new dock step 2/3 names, in order:
/// 1. the dial face (`gauge_face.png`, 200 x 200);
/// 2. the average mark, only when there is an average;
/// 3. the needle — at `needle_rate`, the drawn value: the spring's `x`
///    plus the tremble (the 2026-12-26 task), which the caller adds
///    here only, never to `x`. [`needle_angle`] clamps to 0..400.
///    The dock task: `needle_b` is the second needle's drawn value
///    during a two-agent turn — the same shape over the first, A in the
///    gauge needle's red and B in the second agent's blue grey
///    ([`crate::theme::pair_needle_colors`]); `None` draws today's single
///    needle in the gauge needle's colour;
/// 4. the number, bold 22 px, centred on x=100, baseline y=130 — with a
///    live rate the real rate (the target); without one, and during the
///    sweep, the needle's own `x` rounded, without the tremble, so it
///    goes down with the needle to 0 (the 2026-12-26 task): it changes
///    at most 5 times a second. With no rate yet it reads "—"
///    (`number` is `None`);
/// 5. the odometer, the last 6 digits of `tokens_written`;
/// 6. the hub cap (`gauge_cap.png`, 24 x 24, at (88, 88)).
pub(crate) fn gauge(
    needle_rate: f32,
    // The dock task: the second needle's drawn value during a two-agent
    // turn; `None` draws today's single needle.
    needle_b: Option<f32>,
    number: Option<u32>,
    avg: Option<u32>,
    tokens_written: u64,
    window: &Window,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    // The 2026-12-26 task: whether this gauge draws the moving layers —
    // the needle, the rate number and the hub cap. `false` when the
    // needle rides its own view, a sibling of this window's chat: those
    // layers come from the sibling, painted after this view; the face,
    // the average mark and the odometer stay here.
    needle_layers: bool,
) -> Div {
    let ts = window.text_system();

    // The needle's angle: the drawn value, clamped by `needle_angle` to
    // 0..400. Rate 0 rests at the dial's 0.
    let needle_ang = needle_angle(needle_rate);

    // Layer 2: the average mark's polygon, only when there is an average.
    let avg_polygon = avg.map(|a| {
        rotated_polygon(
            &[(0.0, -79.0), (4.5, -87.0), (-4.5, -87.0)],
            needle_angle(a as f32),
        )
    });
    // Layer 3: the needle's polygon — its tail stops under the hub cap —
    // only when this gauge draws it; the needle's own view draws it
    // otherwise. The dock task: during a two-agent turn a second needle
    // of the same shape rides over the first — A in the gauge needle's
    // red, B in the second agent's blue grey, [`theme::pair_needle_colors`],
    // the one shared source; `needle_b` None keeps today's single
    // needle in the gauge needle's colour.
    let (needle_color, needle_b_color) = theme::pair_needle_colors();
    let needle_polygon =
        needle_layers.then(|| rotated_polygon(&NEEDLE_POLYGON, needle_ang));
    let needle_b_polygon = needle_b
        .filter(|_| needle_layers)
        .map(|x| rotated_polygon(&NEEDLE_POLYGON, needle_angle(x)));

    // Layers 2 and 3 share one canvas: the average mark first, then the
    // needle over it, then the second needle over both. The paint
    // callback works in window space, so the gauge-local points are
    // offset by the canvas's origin.
    let canvas_el = canvas(
        move |_, _, _| {},
        move |bounds, _state, window, _| {
            let origin = bounds.origin;
            if let Some(pts) = &avg_polygon {
                fill_polygon(window, pts, origin, theme::gauge_avg_mark());
            }
            if let Some(pts) = &needle_polygon {
                fill_polygon(window, pts, origin, needle_color);
            }
            if let Some(pts) = &needle_b_polygon {
                fill_polygon(window, pts, origin, needle_b_color);
            }
        },
    )
    .absolute()
    .top(px(0.))
    .left(px(0.))
    .w(px(200.))
    .h(px(200.));

    // Layer 4: the rate, bold 22 px, centred on x=100, baseline y=130 —
    // only when this gauge draws it; the needle's own view places it
    // otherwise. The line height only sets the box; the top is placed so
    // the baseline lands on 130 whatever the line height. The baseline
    // comes from [`text_baseline`] — `baseline_offset` over-reads the
    // negative descent.
    let rate_el = needle_layers.then(|| {
        let mut rate_font = font(theme::DOSSIS_FAMILY);
        rate_font.weight = FontWeight::BOLD;
        let rate_lh = px(30.);
        let rate_font_id = ts.resolve_font(&rate_font);
        let rate_baseline = text_baseline(
            f32::from(ts.ascent(rate_font_id, px(22.))),
            f32::from(ts.descent(rate_font_id, px(22.))),
            f32::from(rate_lh),
        );
        let rate_top = px(130.0 - rate_baseline);
        // The number (throttled by the caller): the real rate with a live
        // rate, the needle's `x` rounded without one; "—" with no rate
        // yet.
        let rate_str = number
            .map(|n| n.to_string())
            .unwrap_or_else(|| "\u{2014}".to_string());
        div()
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
            .child(rate_str)
    });

    // Layer 5: the odometer, the last 6 digits, monospace 12 px. Digit k
    // (0 to 5) is centred on x = 68 + 12.8*k, baseline y=168; the boxes are
    // already in the face image. The baseline comes from [`text_baseline`],
    // as for the rate.
    let mut odo_font = font(theme::MONO);
    odo_font.weight = FontWeight::NORMAL;
    let odo_lh = px(16.);
    let odo_font_id = ts.resolve_font(&odo_font);
    let odo_baseline = text_baseline(
        f32::from(ts.ascent(odo_font_id, px(12.))),
        f32::from(ts.descent(odo_font_id, px(12.))),
        f32::from(odo_lh),
    );
    let odo_top = px(168.0 - odo_baseline);
    let odo_str = odometer_text(tokens_written);
    let odo_els: Vec<Div> = odo_str
        .chars()
        .enumerate()
        .map(|(k, ch)| {
            let x = 68.0 + 12.8 * k as f32;
            div()
                .absolute()
                .top(odo_top)
                .left(px(x - 5.5))
                .w(px(11.))
                .h(odo_lh)
                .text_center()
                .whitespace_nowrap()
                .font_family(theme::MONO)
                .font_weight(FontWeight::NORMAL)
                .text_size(px(12.))
                .line_height(odo_lh)
                // The thousands — the first three digits — take the app's
                // cyan; the last three keep the gauge text. Same font,
                // size and places either way.
                .text_color(if is_thousands_digit(k) {
                    theme::gauge_thousands()
                } else {
                    theme::gauge_text()
                })
                .child(ch.to_string())
        })
        .collect();

    // Layer 1: the dial face, 200 x 200 at (0, 0). Layer 6: the hub cap,
    // 24 x 24 at (88, 88), over the needle's pivot — only when this gauge
    // draws it; the needle's own view places it otherwise.
    let face_el = img("gauge_face.png")
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .w(px(200.))
        .h(px(200.));
    let cap_el = needle_layers.then(|| {
        img("gauge_cap.png")
            .absolute()
            .top(px(88.))
            .left(px(88.))
            .w(px(24.))
            .h(px(24.))
    });

    div()
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("speed-gauge".into(), bounds);
                // The 2026-12-26 task: the needle layers' marker — a
                // zero-size box at the gauge's centre, written while this
                // gauge draws the needle, the number and the cap, removed
                // while the needle's own view draws them. The tests read
                // it to tell the two ways apart; in normal use the probe
                // is written but never read.
                let mut probe = probe.borrow_mut();
                if needle_layers {
                    probe.insert(
                        "gauge-needle".into(),
                        Bounds::new(
                            point(bounds.origin.x + px(CENTRE), bounds.origin.y + px(CENTRE)),
                            size(px(0.), px(0.)),
                        ),
                    );
                } else {
                    probe.remove("gauge-needle");
                }
            }
        })
        .relative()
        .w(px(200.))
        .h(px(200.))
        .child(face_el)
        .child(canvas_el)
        .when_some(rate_el, |this, el| this.child(el))
        .children(odo_els)
        .when_some(cap_el, |this, el| this.child(el))
}

#[cfg(test)]
mod tests {
    // Explicit imports, no glob: gauge.rs's `use super::*;` pulls gpui, whose
    // `test` macro would shadow the built-in `#[test]` (the note at the top
    // of layout_test.rs).
    use super::{
        is_thousands_digit, needle_angle, odometer_text, pair_needle_angles, pair_number,
        text_baseline, tremble, tremble_amplitude, Needle, NeedleMode,
    };
    use std::time::Duration;

    /// New dock step 2/3: the needle's angle maps the rate onto the dial —
    /// rate 0 rests at -135 (the dial's 0, lower left), 200 points up (0),
    /// 400 at +135, and anything over 400 clamps to +135.
    #[test]
    fn needle_angle_maps_the_rate_onto_the_dial() {
        let near = |a: f32, b: f32| (a - b).abs() <= 1e-3;
        assert!(near(needle_angle(0.0), -135.0), "rate 0: {}", needle_angle(0.0));
        assert!(near(needle_angle(200.0), 0.0), "rate 200: {}", needle_angle(200.0));
        assert!(near(needle_angle(400.0), 135.0), "rate 400: {}", needle_angle(400.0));
        assert!(
            near(needle_angle(500.0), 135.0),
            "rate 500 clamps: {}",
            needle_angle(500.0)
        );
        assert!(near(needle_angle(190.0), -6.75), "rate 190: {}", needle_angle(190.0));
    }

    /// The dock task: during a two-agent turn the two needle angles are
    /// each agent's own rate mapped by [`needle_angle`].
    #[test]
    fn pair_needle_angles_gives_each_agent_its_own_angle() {
        assert_eq!(
            pair_needle_angles(120.0, 80.0),
            (needle_angle(120.0), needle_angle(80.0))
        );
    }

    /// The dock task: the centre number is the sum of the rates that
    /// stream — `None` when neither streams, the one rate when a single
    /// agent streams.
    #[test]
    fn pair_number_sums_the_rates_that_stream() {
        assert_eq!(pair_number(Some(120.0), Some(80.0)), Some(200));
        assert_eq!(pair_number(None, None), None);
        assert_eq!(pair_number(Some(120.0), None), Some(120));
        assert_eq!(pair_number(None, Some(80.0)), Some(80));
    }

    /// New dock step 2/3: the odometer shows the last 6 digits of the
    /// tokens written, zero-padded. The colour of each digit: the first
    /// three (the thousands) take the app's cyan, the last three keep the
    /// gauge text — `is_thousands_digit` is the single source the gauge
    /// and this test share.
    #[test]
    fn odometer_text_shows_the_last_six_digits() {
        assert_eq!(odometer_text(1024), "001024");
        assert_eq!(odometer_text(12_345_678), "345678");
        // The colour of each of the six digits, left to right: the
        // thousands (the first three) cyan, the rest the gauge text.
        let colour_is_cyan: Vec<bool> = (0..6).map(is_thousands_digit).collect();
        assert_eq!(colour_is_cyan, vec![true, true, true, false, false, false]);
    }

    /// The speed cell fix: gpui reports a negative descent for the dock's
    /// fonts, so `text_baseline` takes the descent's absolute value — a
    /// descent of 6 and of -6 give the same baseline.
    #[test]
    fn text_baseline_ignores_the_descent_sign() {
        let up = text_baseline(18.0, 6.0, 30.0);
        let down = text_baseline(18.0, -6.0, 30.0);
        assert_eq!(up, down, "descent 6: {up}, descent -6: {down}");
    }

    /// The 2026-12-26 task: the needle's spring — the Sweep mode keeps
    /// today's figures: from 0 to 216 it peaks between 230 and 255 (it
    /// overshoots a little) and settles on 216.
    #[test]
    fn needle_sweep_peaks_once_and_settles_on_its_target() {
        let mut n = Needle::new();
        let mut peak = 0.0f32;
        // 1000 frames of 16 ms: 16 s, far past the ~1.2 s settle.
        for _ in 0..1000 {
            n.advance(216.0, Duration::from_millis(16), NeedleMode::Sweep);
            peak = peak.max(n.x);
        }
        assert!(peak > 230.0 && peak < 255.0, "peak {peak}");
        assert!((n.x - 216.0).abs() < 1e-3, "settles on 216, got {}", n.x);
        assert!(n.v.abs() < 1e-3, "and rests, v = {}", n.v);
    }

    /// The 2026-12-26 task: the Writing spring, with 16 ms frames — from
    /// 0 to 220 it reaches 198 in 0.73 s (within 0.06) and never passes
    /// 222.
    #[test]
    fn needle_writing_rises_to_its_target() {
        let mut n = Needle::new();
        let mut reached: Option<f32> = None;
        let mut peak = 0.0f32;
        let mut t = 0.0f32;
        // 200 frames of 16 ms: 3.2 s, far past the settle.
        for _ in 0..200 {
            n.advance(220.0, Duration::from_millis(16), NeedleMode::Writing);
            t += 0.016;
            peak = peak.max(n.x);
            if reached.is_none() && n.x >= 198.0 {
                reached = Some(t);
            }
        }
        let reached = reached.expect("the needle reaches 198");
        assert!(
            (reached - 0.73).abs() <= 0.06,
            "reaches 198 at {reached} s, want 0.73 +- 0.06"
        );
        assert!(peak <= 222.0, "the needle passed 222: peak {peak}");
        assert!(
            (n.x - 220.0).abs() < 1e-3,
            "settles on 220, got {}",
            n.x
        );
    }

    /// The 2026-12-26 task: the Rest spring, with 16 ms frames — from 220
    /// to 0 it is at 172 after 0.45 s (within 4) and under 22 after
    /// 1.92 s.
    #[test]
    fn needle_rest_falls_to_zero() {
        let mut n = Needle::new();
        n.x = 220.0;
        // 28 frames of 16 ms: 0.448 s, the 0.45 s mark within a frame.
        for _ in 0..28 {
            n.advance(0.0, Duration::from_millis(16), NeedleMode::Rest);
        }
        assert!(
            (n.x - 172.0).abs() <= 4.0,
            "after 0.45 s the needle is at {}, want 172 +- 4",
            n.x
        );
        // 92 more frames: 120 frames, 1.92 s.
        for _ in 0..92 {
            n.advance(0.0, Duration::from_millis(16), NeedleMode::Rest);
        }
        assert!(
            n.x < 22.0,
            "after 1.92 s the needle is at {}, want under 22",
            n.x
        );
    }

    /// The 2026-12-26 task: the sub-stepping — 16 ms and 6 ms frames end
    /// on the same value, and their peaks differ by less than 3, so the
    /// motion looks the same at 60, 145 and 165 Hz.
    #[test]
    fn needle_agrees_across_frame_rates() {
        fn run(frame_ms: u64) -> (f32, f32) {
            let mut n = Needle::new();
            let mut peak = 0.0f32;
            for _ in 0..4000 {
                n.advance(216.0, Duration::from_millis(frame_ms), NeedleMode::Writing);
                peak = peak.max(n.x);
            }
            (n.x, peak)
        }
        let (x16, peak16) = run(16);
        let (x6, peak6) = run(6);
        assert!(
            (x16 - x6).abs() < 1e-3,
            "16 ms ends {x16}, 6 ms ends {x6}"
        );
        assert!(
            (peak16 - peak6).abs() < 3.0,
            "peaks {peak16} vs {peak6}"
        );
    }

    /// The 2026-12-26 task: the tremble — never moves the drawn value
    /// more than its amplitude, and it is 0 without a turn.
    #[test]
    fn tremble_stays_within_its_amplitude() {
        for i in 0..2000 {
            let t = i as f32 * 0.005;
            let v = tremble(t, 1.6);
            assert!(v.abs() <= 1.6, "tremble({t}) = {v}");
        }
    }

    /// The 2026-12-26 task: the tremble's amplitude — 1.6 while there is
    /// a live rate, 0 without one, also while a turn runs.
    #[test]
    fn tremble_amplitude_follows_the_live_rate() {
        assert!((tremble_amplitude(Some(100.0)) - 1.6).abs() < 1e-6);
        assert_eq!(tremble_amplitude(None), 0.0);
    }
}