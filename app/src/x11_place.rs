//! The 2026-12-26 task (STEP 2): the window opens where Juan left it.
//! Under X11 (XWayland) an app can ask for its place; under Wayland it
//! cannot, and then everything here does nothing — gpui 0.3.0 never
//! asks for a place in its size hints, so GNOME centres the window and
//! this module moves it after it is shown.
//!
//! Everything here is in physical pixels; `window.json` stays in
//! logical pixels, so the two are converted with
//! [`to_physical`] and [`to_logical`] and `window.scale_factor()`. The
//! module opens its own connection (x11rb) and takes the window id from
//! the window's raw handle (Xcb). Every error is one line on stderr and
//! the window stays where the desktop put it: no panic, no unwrap on
//! the connection.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{point, px, size, App, AppContext, Bounds, Pixels, Window, WindowBounds};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::connection::Connection;
use x11rb::protocol::randr;
use x11rb::protocol::xproto::{self, ConfigureWindowAux};

use crate::window_state::{self, WindowState};

/// A rectangle in physical pixels: the place `(x, y)` and the size
/// `(w, h)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// The difference between two rectangles: `got` minus `wanted`, side
/// by side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Delta {
    pub dx: i32,
    pub dy: i32,
    pub dw: i32,
    pub dh: i32,
}

/// Logical pixels to physical pixels at `scale`.
pub fn to_physical(value: f32, scale: f32) -> i32 {
    (value * scale).round() as i32
}

/// Physical pixels back to logical pixels at `scale`.
pub fn to_logical(value: i32, scale: f32) -> f32 {
    value as f32 / scale
}

/// The outer rectangle from the visible frame and the shadow on each
/// side: the shadow goes outside the frame on every side that is not
/// tiled (`0` there, the window manager's shadow on a free one).
pub fn outer_rect(inner: Rect, shadow: [i32; 4]) -> Rect {
    Rect {
        x: inner.x - shadow[0],
        y: inner.y - shadow[1],
        w: inner.w + shadow[0] + shadow[2],
        h: inner.h + shadow[1] + shadow[3],
    }
}

/// The difference between the rect obtained and the one wanted, or
/// `None` when the window already sits on the wanted rect.
pub fn difference(wanted: Rect, got: Rect) -> Option<Delta> {
    let d = Delta {
        dx: got.x - wanted.x,
        dy: got.y - wanted.y,
        dw: got.w - wanted.w,
        dh: got.h - wanted.h,
    };
    (d.dx != 0 || d.dy != 0 || d.dw != 0 || d.dh != 0).then_some(d)
}

/// The correction's ask: the ask that produced `got`, shifted by the
/// difference between the rect obtained and the one wanted — the way
/// back onto `wanted`. `None` when there is no difference.
pub fn corrected_ask(outer: Rect, wanted: Rect, got: Rect) -> Option<Rect> {
    let d = difference(wanted, got)?;
    Some(Rect {
        x: outer.x - d.dx,
        y: outer.y - d.dy,
        w: outer.w - d.dw,
        h: outer.h - d.dh,
    })
}

/// The monitor check: at least 100 x 100 px of the rect on one of the
/// monitors given — each monitor is `(x, y, width, height)` in physical
/// pixels.
pub fn on_a_monitor(rect: Rect, monitors: &[(i32, i32, i32, i32)]) -> bool {
    monitors.iter().any(|&(mx, my, mw, mh)| {
        let overlap_w = (rect.x + rect.w).min(mx + mw) - rect.x.max(mx);
        let overlap_h = (rect.y + rect.h).min(my + mh) - rect.y.max(my);
        overlap_w >= 100 && overlap_h >= 100
    })
}

/// The window's id from the window's raw handle, when the window is an
/// Xcb window (X11/XWayland). `None` under Wayland or on any other
/// platform: then everything in this module does nothing.
pub fn xcb_window_id(window: &Window) -> Option<u32> {
    // gpui's own `Window::window_handle` returns the gpui handle; the
    // raw one (the trait's) carries the Xcb window id.
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Xcb(xcb) => Some(xcb.window.get()),
        _ => None,
    }
}

/// The shadow on each side of the visible frame — `[left, top, right,
/// bottom]` in physical pixels — from the outer and the inner logical
/// rectangles at `scale`: the frame inside the outer rectangle, the
/// shadow outside it. Never negative: 0 on a tiled side, the window
/// manager's shadow on a free one.
pub fn shadow(outer: Bounds<Pixels>, inner: Bounds<Pixels>, scale: f32) -> [i32; 4] {
    let left = (f32::from(inner.origin.x) - f32::from(outer.origin.x)).max(0.0);
    let top = (f32::from(inner.origin.y) - f32::from(outer.origin.y)).max(0.0);
    let right = ((f32::from(outer.origin.x) + f32::from(outer.size.width))
        - (f32::from(inner.origin.x) + f32::from(inner.size.width)))
    .max(0.0);
    let bottom = ((f32::from(outer.origin.y) + f32::from(outer.size.height))
        - (f32::from(inner.origin.y) + f32::from(inner.size.height)))
    .max(0.0);
    [
        to_physical(left, scale),
        to_physical(top, scale),
        to_physical(right, scale),
        to_physical(bottom, scale),
    ]
}

/// The shadow on each side of the visible frame — `[left, top, right,
/// bottom]` in physical pixels — read at this moment: the difference
/// between `window_bounds()` and `inner_window_bounds()`.
fn shadow_sides(window: &Window) -> [i32; 4] {
    let scale = window.scale_factor();
    let outer = window.window_bounds().get_bounds();
    let inner = window.inner_window_bounds().get_bounds();
    shadow(outer, inner, scale)
}

/// The visible frame from the outer rectangle and the shadow on each
/// side: the frame is the outer rectangle with the shadow taken off.
/// The way back from [`outer_rect`]: `inner_rect(outer_rect(frame,
/// shadow), shadow)` is the frame again.
pub fn inner_rect(outer: Rect, shadow: [i32; 4]) -> Rect {
    Rect {
        x: outer.x + shadow[0],
        y: outer.y + shadow[1],
        w: outer.w - shadow[0] - shadow[2],
        h: outer.h - shadow[1] - shadow[3],
    }
}

/// One ConfigureWindow of the outer rectangle: the module's own
/// connection, the window id from the raw handle. `false` with one line
/// on stderr when the window cannot be reached.
fn configure(window: &Window, outer: Rect) -> bool {
    let Some(id) = xcb_window_id(window) else {
        return false;
    };
    let conn = match x11rb::connect(None) {
        Ok((conn, _screen)) => conn,
        Err(e) => {
            eprintln!("x11_place: cannot connect to the X server: {e}");
            return false;
        }
    };
    let aux = ConfigureWindowAux::new()
        .x(outer.x)
        .y(outer.y)
        .width(outer.w as u32)
        .height(outer.h as u32);
    match xproto::configure_window(&conn, id, &aux) {
        Ok(cookie) => {
            if let Err(e) = cookie.check() {
                eprintln!("x11_place: the configure was refused: {e}");
                return false;
            }
        }
        Err(e) => {
            eprintln!("x11_place: configure failed: {e}");
            return false;
        }
    }
    if let Err(e) = conn.flush() {
        eprintln!("x11_place: the flush failed: {e}");
        return false;
    }
    true
}

/// The visible frame in physical pixels: the place from
/// `translate_coordinates` of the window to the root — gpui keeps an
/// old origin after some resizes — and the invisible shadow (the
/// difference between `window_bounds()` and `inner_window_bounds()`)
/// taken off. `None` without an Xcb handle or when the X server cannot
/// be reached; the window then stays where the desktop put it.
pub fn real_rect(window: &Window) -> Option<Rect> {
    let id = xcb_window_id(window)?;
    let (conn, screen) = match x11rb::connect(None) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("x11_place: cannot connect to the X server: {e}");
            return None;
        }
    };
    let Some(root) = conn.setup().roots.get(screen).map(|screen| screen.root) else {
        eprintln!("x11_place: the setup has no root window");
        return None;
    };
    let translated = xproto::translate_coordinates(&conn, id, root, 0, 0);
    let reply = match translated {
        Ok(cookie) => match cookie.reply() {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("x11_place: translate_coordinates failed: {e}");
                return None;
            }
        },
        Err(e) => {
            eprintln!("x11_place: translate_coordinates failed: {e}");
            return None;
        }
    };
    let scale = window.scale_factor();
    let shadow = shadow_sides(window);
    let inner = window.inner_window_bounds().get_bounds();
    let outer = Rect {
        x: i32::from(reply.dst_x),
        y: i32::from(reply.dst_y),
        w: to_physical(f32::from(inner.size.width), scale) + shadow[0] + shadow[2],
        h: to_physical(f32::from(inner.size.height), scale) + shadow[1] + shadow[3],
    };
    Some(inner_rect(outer, shadow))
}

/// The visible frame in logical pixels — the [`real_rect`] of the
/// window converted with `window.scale_factor()`, for the saved record.
pub fn real_bounds(window: &Window) -> Option<Bounds<Pixels>> {
    let rect = real_rect(window)?;
    let scale = window.scale_factor();
    Some(Bounds::new(
        point(
            px(to_logical(rect.x, scale)),
            px(to_logical(rect.y, scale)),
        ),
        size(
            px(to_logical(rect.w, scale)),
            px(to_logical(rect.h, scale)),
        ),
    ))
}

/// The monitors RandR gives now, in physical pixels — `(x, y, width,
/// height)` each. Empty, with one line on stderr, when the X server
/// cannot be reached or RandR does not answer.
pub fn monitors() -> Vec<(i32, i32, i32, i32)> {
    let (conn, screen) = match x11rb::connect(None) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("x11_place: cannot connect to the X server: {e}");
            return Vec::new();
        }
    };
    let Some(root) = conn.setup().roots.get(screen).map(|screen| screen.root) else {
        eprintln!("x11_place: the setup has no root window");
        return Vec::new();
    };
    let monitors_cookie = match randr::get_monitors(&conn, root, false) {
        Ok(cookie) => cookie,
        Err(e) => {
            eprintln!("x11_place: the RandR monitors failed: {e}");
            return Vec::new();
        }
    };
    let reply = match monitors_cookie.reply() {
        Ok(reply) => reply,
        Err(e) => {
            eprintln!("x11_place: the RandR monitors failed: {e}");
            return Vec::new();
        }
    };
    reply
        .monitors
        .iter()
        .map(|m| {
            (
                i32::from(m.x),
                i32::from(m.y),
                i32::from(m.width),
                i32::from(m.height),
            )
        })
        .collect()
}

/// The corrections at most: 200 ms after the placing, the real rect is
/// compared with the wanted one and corrected by the difference — at
/// most [`MAX_CORRECTIONS`] times.
const MAX_CORRECTIONS: u32 = 2;
const CORRECTION_WAIT: Duration = Duration::from_millis(200);
/// How long the placing waits for the window to be shown, polling every
/// 50 ms.
const SHOW_WAIT: Duration = Duration::from_millis(50);
const SHOW_TRIES: u32 = 40;

/// Place the window at `rect` — the visible frame in physical pixels —
/// once, after it is shown: a ConfigureWindow of the rect plus the
/// shadow on each side, read at this moment. When the saved state was
/// maximized or fullscreen, the window is placed first and then
/// maximized or fullscreened, so it lands on the right monitor.
///
/// 200 ms later [`real_rect`] is compared with `rect` and corrected by
/// the difference, at most [`MAX_CORRECTIONS`] times — and never once
/// the window is no longer windowed (the desktop took it). When the
/// placing ends — corrections done or stopped — `placing` goes false
/// and one line is logged (stderr and `place.log`).
///
/// `false`, with the window staying where the desktop put it, when
/// there is no Xcb handle (Wayland).
pub fn place(
    window: &Window,
    rect: Rect,
    state: WindowState,
    cx: &mut App,
    placing: Rc<RefCell<bool>>,
) -> bool {
    if xcb_window_id(window).is_none() {
        return false;
    }
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        // Wait for the window to be shown: before the first map the
        // bounds gpui reports are not the window's yet.
        let mut shown = false;
        for _ in 0..SHOW_TRIES {
            let visible = cx
                .update_window(handle, |_, window, _| window.is_visible())
                .unwrap_or(false);
            if visible {
                shown = true;
                break;
            }
            cx.background_executor().timer(SHOW_WAIT).await;
        }
        if !shown {
            eprintln!("x11_place: the window was never shown; it stays where the desktop put it");
            *placing.borrow_mut() = false;
            return;
        }
        let shadow = cx
            .update_window(handle, |_, window, _| shadow_sides(window))
            .unwrap_or([0; 4]);
        let mut outer = outer_rect(rect, shadow);
        if !cx
            .update_window(handle, |_, window, _| configure(window, outer))
            .unwrap_or(false)
        {
            *placing.borrow_mut() = false;
            return;
        }
        // Maximised or fullscreen: place first, then the state, so the
        // window lands on the right monitor.
        match state {
            WindowState::Maximized => {
                cx.update_window(handle, |_, window, _| window.zoom_window())
                    .ok();
            }
            WindowState::Fullscreen
                if !cx
                    .update_window(handle, |_, window, _| {
                        matches!(window.window_bounds(), WindowBounds::Fullscreen(_))
                    })
                    .unwrap_or(true) =>
            {
                cx.update_window(handle, |_, window, _| window.toggle_fullscreen())
                    .ok();
            }
            WindowState::Windowed | WindowState::Fullscreen => {}
        }
        let mut corrections = 0;
        while corrections < MAX_CORRECTIONS {
            cx.background_executor().timer(CORRECTION_WAIT).await;
            // The desktop may have taken the window (maximized, moved):
            // no correction then, and the window stays where it is.
            let fresh = cx.update_window(handle, |_, window, _| {
                match window.window_bounds() {
                    WindowBounds::Windowed(_) => real_rect(window),
                    _ => None,
                }
            });
            let Ok(Some(measured)) = fresh else { break };
            let Some(next) = corrected_ask(outer, rect, measured) else {
                break;
            };
            outer = next;
            corrections += 1;
            let ok = cx
                .update_window(handle, |_, window, _| configure(window, outer))
                .unwrap_or(false);
            if !ok {
                break;
            }
        }
        // The placing has ended: saving starts again, and the wanted
        // rectangle, the one obtained — measured once more, 200 ms
        // after the last correction — and the number of corrections go
        // to stderr and place.log.
        cx.background_executor().timer(CORRECTION_WAIT).await;
        let fresh = cx.update_window(handle, |_, window, _| {
            match window.window_bounds() {
                WindowBounds::Windowed(_) => real_rect(window),
                _ => None,
            }
        });
        let got = fresh.ok().flatten();
        *placing.borrow_mut() = false;
        window_state::log_place(rect, got, corrections);
    })
    .detach();
    true
}

#[cfg(test)]
mod tests {
    use super::{
        corrected_ask, difference, inner_rect, on_a_monitor, outer_rect, shadow, to_logical,
        to_physical, Delta, Rect,
    };
    use gpui::{point, px, size, Bounds};

    /// Logical to physical and back at 1.0 and 1.25 — the numbers the
    /// real window gave under X11: 2456, 406 at 1376 x 1152 logical,
    /// scale 1.25.
    #[test]
    fn logical_and_physical_at_one_and_a_quarter() {
        // Scale 1.0: the two are the same numbers.
        assert_eq!(to_physical(100.0, 1.0), 100);
        assert_eq!(to_physical(0.0, 1.0), 0);
        assert_eq!(to_logical(100, 1.0), 100.0);
        assert_eq!(to_logical(-37, 1.0), -37.0);
        // Scale 1.25: the place of the real window.
        assert_eq!(to_physical(2456.0, 1.25), 3070);
        assert_eq!(to_physical(406.0, 1.25), 508); // 507.5 rounds away from zero
        assert_eq!(to_physical(1376.0, 1.25), 1720);
        assert_eq!(to_physical(1152.0, 1.25), 1440);
        assert_eq!(to_logical(3070, 1.25), 2456.0);
        assert_eq!(to_logical(1720, 1.25), 1376.0);
        assert_eq!(to_logical(1440, 1.25), 1152.0);
    }

    /// The outer rectangle from the frame and the shadow: tiled on one
    /// side (0 there) and free on the others (the shadow outside).
    #[test]
    fn the_outer_rectangle_from_the_frame_and_the_shadow() {
        let frame = Rect {
            x: 100,
            y: 80,
            w: 800,
            h: 600,
        };
        // Tiled right and bottom: no shadow there.
        assert_eq!(
            outer_rect(frame, [10, 20, 0, 0]),
            Rect {
                x: 90,
                y: 60,
                w: 810,
                h: 620,
            }
        );
        // Free on every side: the shadow goes outside on all four.
        assert_eq!(
            outer_rect(frame, [10, 20, 10, 20]),
            Rect {
                x: 90,
                y: 60,
                w: 820,
                h: 640,
            }
        );
        // No shadow anywhere: the frame is the outer rectangle.
        assert_eq!(outer_rect(frame, [0, 0, 0, 0]), frame);
    }

    /// The shadow on each side: the frame inside the outer rectangle,
    /// the shadow outside it — 25 on the four sides at scale 1.25, and
    /// 0 when the two rectangles are the same.
    #[test]
    fn the_shadow_on_the_four_sides() {
        let outer = Bounds::new(point(px(100.0), px(50.0)), size(px(1000.0), px(800.0)));
        let inner = Bounds::new(point(px(120.0), px(70.0)), size(px(960.0), px(760.0)));
        assert_eq!(shadow(outer, inner, 1.25), [25, 25, 25, 25]);
        // The same rectangle twice: no shadow anywhere.
        assert_eq!(shadow(outer, outer, 1.25), [0, 0, 0, 0]);
    }

    /// There and back: from the frame and the shadow, `outer_rect`
    /// gives the outer rectangle, and `inner_rect` — the frame
    /// `real_rect` computes from it — is the first one again.
    #[test]
    fn there_and_back() {
        let frame = Rect {
            x: 100,
            y: 50,
            w: 1000,
            h: 800,
        };
        let shadow = [25, 25, 25, 25];
        let outer = outer_rect(frame, shadow);
        assert_eq!(
            outer,
            Rect {
                x: 75,
                y: 25,
                w: 1050,
                h: 850,
            }
        );
        assert_eq!(inner_rect(outer, shadow), frame);
    }

    /// The correction from the difference: the window sits at `got` but
    /// must be at `wanted`; the ask that produced `got` shifts by the
    /// difference, and no difference means no correction.
    #[test]
    fn the_correction_from_the_difference() {
        let wanted = Rect {
            x: 100,
            y: 100,
            w: 800,
            h: 600,
        };
        let got = Rect {
            x: 110,
            y: 105,
            w: 810,
            h: 605,
        };
        assert_eq!(
            difference(wanted, got),
            Some(Delta {
                dx: 10,
                dy: 5,
                dw: 10,
                dh: 5,
            })
        );
        assert_eq!(difference(wanted, wanted), None);
        let outer = Rect {
            x: 90,
            y: 80,
            w: 820,
            h: 640,
        };
        // The ask shifted by the difference: 10 left, 5 up, 10 less
        // wide and high.
        assert_eq!(
            corrected_ask(outer, wanted, got),
            Some(Rect {
                x: 80,
                y: 75,
                w: 810,
                h: 635,
            })
        );
        // The window already sits on the wanted rect: no correction.
        assert_eq!(corrected_ask(outer, wanted, wanted), None);
    }

    /// The monitor check: at least 100 x 100 px on one of the monitors.
    #[test]
    fn the_monitor_check() {
        let monitors = [(0, 0, 1920, 1080)];
        assert!(on_a_monitor(
            Rect {
                x: 100,
                y: 50,
                w: 800,
                h: 600,
            },
            &monitors
        ));
        // A sliver under 100 px wide fails.
        assert!(!on_a_monitor(
            Rect {
                x: 1870,
                y: 0,
                w: 960,
                h: 700,
            },
            &monitors
        ));
        // Exactly 100 x 100 px passes.
        assert!(on_a_monitor(
            Rect {
                x: 1820,
                y: 0,
                w: 960,
                h: 700,
            },
            &monitors
        ));
        assert!(on_a_monitor(
            Rect {
                x: 0,
                y: 0,
                w: 100,
                h: 100,
            },
            &monitors
        ));
        assert!(!on_a_monitor(
            Rect {
                x: 0,
                y: 0,
                w: 99,
                h: 100,
            },
            &monitors
        ));
        // Nowhere near: no monitor at all gives the overlap.
        assert!(!on_a_monitor(
            Rect {
                x: 5000,
                y: 5000,
                w: 960,
                h: 700,
            },
            &monitors
        ));
        // No monitors given: nowhere.
        assert!(!on_a_monitor(Rect::default(), &[]));
    }
}