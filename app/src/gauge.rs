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

/// Rotates the polygon `pts` (offsets from the centre, y down) by
/// `angle_deg` and places it in the gauge's 200 x 200 local coordinates
/// (the centre at (100, 100)).
fn rotated_polygon(pts: &[(f32, f32)], angle_deg: f32) -> Vec<Point<Pixels>> {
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
fn fill_polygon(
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
/// 3. the needle;
/// 4. the rate, bold 22 px, centred on x=100, baseline y=130;
/// 5. the odometer, the last 6 digits of `tokens_written`;
/// 6. the hub cap (`gauge_cap.png`, 24 x 24, at (88, 88)).
///
/// With no rate yet the rate reads "—" and the needle rests at 0.
pub(crate) fn gauge(
    rate: Option<u32>,
    avg: Option<u32>,
    tokens_written: u64,
    window: &Window,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> Div {
    let ts = window.text_system();

    // The needle's angle: rate 0 (or no rate yet) rests at the dial's 0.
    let rate_f = rate.map_or(0.0, |r| r as f32);
    let needle_ang = needle_angle(rate_f);

    // Layer 2: the average mark's polygon, only when there is an average.
    let avg_polygon = avg.map(|a| {
        rotated_polygon(
            &[(0.0, -79.0), (4.5, -87.0), (-4.5, -87.0)],
            needle_angle(a as f32),
        )
    });
    // Layer 3: the needle's polygon — its tail stops under the hub cap.
    let needle_polygon = rotated_polygon(
        &[(0.0, -76.0), (3.0, 0.0), (2.0, 9.0), (-2.0, 9.0), (-3.0, 0.0)],
        needle_ang,
    );

    // Layers 2 and 3 share one canvas: the average mark first, then the
    // needle over it. The paint callback works in window space, so the
    // gauge-local points are offset by the canvas's origin.
    let canvas_el = canvas(
        move |_, _, _| {},
        move |bounds, _state, window, _| {
            let origin = bounds.origin;
            if let Some(pts) = &avg_polygon {
                fill_polygon(window, pts, origin, theme::gauge_avg_mark());
            }
            fill_polygon(window, &needle_polygon, origin, theme::gauge_needle());
        },
    )
    .absolute()
    .top(px(0.))
    .left(px(0.))
    .w(px(200.))
    .h(px(200.));

    // Layer 4: the rate, bold 22 px, centred on x=100, baseline y=130. The
    // line height only sets the box; the top is placed so the baseline lands
    // on 130 whatever the line height. The baseline comes from
    // [`text_baseline`] — `baseline_offset` over-reads the negative descent.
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
    let rate_str = rate
        .map(|r| r.to_string())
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
                .text_color(theme::gauge_text())
                .child(ch.to_string())
        })
        .collect();

    // Layer 1: the dial face, 200 x 200 at (0, 0). Layer 6: the hub cap,
    // 24 x 24 at (88, 88), over the needle's pivot.
    let face_el = img("gauge_face.png")
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .w(px(200.))
        .h(px(200.));
    let cap_el = img("gauge_cap.png")
        .absolute()
        .top(px(88.))
        .left(px(88.))
        .w(px(24.))
        .h(px(24.));

    div()
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("speed-gauge".into(), bounds);
            }
        })
        .relative()
        .w(px(200.))
        .h(px(200.))
        .child(face_el)
        .child(canvas_el)
        .child(rate_el)
        .children(odo_els)
        .child(cap_el)
}

#[cfg(test)]
mod tests {
    // Explicit imports, no glob: gauge.rs's `use super::*;` pulls gpui, whose
    // `test` macro would shadow the built-in `#[test]` (the note at the top
    // of layout_test.rs).
    use super::{needle_angle, odometer_text, text_baseline};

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

    /// New dock step 2/3: the odometer shows the last 6 digits of the
    /// tokens written, zero-padded.
    #[test]
    fn odometer_text_shows_the_last_six_digits() {
        assert_eq!(odometer_text(1024), "001024");
        assert_eq!(odometer_text(12_345_678), "345678");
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
}