//! The 2026-12-26 task: the window opens where Juan left it — the
//! bounds and the state saved 300 ms after the last change, recalled at
//! start.
//!
//! The file is `~/.local/state/dsh-app/window.json`, written through a
//! temporary file and a rename, the way [`super::last_folder`] does it —
//! a crash mid-write leaves the old memory in place. It is NOT in
//! `layout.json`: other code saves that struct whole and would erase it.
//!
//! The saved bounds are the window's INNER bounds (`Window::
//! inner_window_bounds`): the window draws its own shadow, and saving
//! the outer size would make it grow at every start. While maximized
//! or fullscreen, the last windowed bounds ride as the restore size.

use std::path::{Path, PathBuf};

use gpui::{px, point, size, Bounds, Pixels, Window, WindowBounds};
use serde::{Deserialize, Serialize};

use crate::x11_place;

/// The window's state: windowed, maximized or fullscreen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowState {
    Windowed,
    Maximized,
    Fullscreen,
}

/// The saved window: where it was and how — `x`, `y`, `width` and
/// `height` in pixels, and the state.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowRecord {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub state: WindowState,
}

fn state_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| {
        Path::new(&home)
            .join(".local")
            .join("state")
            .join("dsh-app")
    })
}

/// Remember the window: written through a temporary file and a rename,
/// so a crash mid-write leaves the old memory in place.
pub fn save(record: &WindowRecord) {
    if let Some(dir) = state_dir() {
        let _ = save_in(&dir, record);
    }
}

fn save_in(dir: &Path, record: &WindowRecord) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("window.{}.tmp", std::process::id()));
    let text = serde_json::to_string_pretty(record)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, dir.join("window.json"))
}

/// Recall the window: `None` when the file is missing or broken — the
/// default opens.
pub fn load() -> Option<WindowRecord> {
    state_dir().and_then(|dir| load_in(&dir))
}

fn load_in(dir: &Path) -> Option<WindowRecord> {
    let text = std::fs::read_to_string(dir.join("window.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// The size check: the window is at least 600 x 400.
fn size_ok(record: &WindowRecord) -> bool {
    record.width >= 600.0 && record.height >= 400.0
}

/// The monitor check: at least 100 x 100 px of the window would be on
/// one of the monitors given — the overlap with some monitor is at
/// least 100 px wide and 100 px high. Each monitor is
/// `(x, y, width, height)` in pixels.
fn on_a_monitor(record: &WindowRecord, monitors: &[(f32, f32, f32, f32)]) -> bool {
    monitors.iter().any(|&(mx, my, mw, mh)| {
        let overlap_w = (record.x + record.width).min(mx + mw) - record.x.max(mx);
        let overlap_h = (record.y + record.height).min(my + mh) - record.y.max(my);
        overlap_w >= 100.0 && overlap_h >= 100.0
    })
}

/// The bounds to open the window with: the saved ones when the file
/// holds a usable window — the size at least 600 x 400 and at least
/// 100 x 100 px of it on one of the monitors given — and `default`
/// otherwise: the file missing or broken, the size under 600 x 400, or
/// the place outside the monitors. The monitors are a parameter so the
/// tests can fake them.
pub fn startup_bounds(
    saved: Option<WindowRecord>,
    monitors: &[(f32, f32, f32, f32)],
    default: WindowBounds,
) -> WindowBounds {
    let Some(record) = saved.filter(|r| size_ok(r) && on_a_monitor(r, monitors)) else {
        return default;
    };
    let bounds = Bounds::new(
        point(px(record.x), px(record.y)),
        size(px(record.width), px(record.height)),
    );
    match record.state {
        WindowState::Windowed => WindowBounds::Windowed(bounds),
        WindowState::Maximized => WindowBounds::Maximized(bounds),
        WindowState::Fullscreen => WindowBounds::Fullscreen(bounds),
    }
}

/// The record to save, from the window's state right now. When the
/// window has an Xcb handle, the place and the size come from the real
/// rectangle ([`x11_place::real_bounds`], logical pixels): a window
/// held in half a screen is "windowed" with that rectangle. Without
/// one (Wayland) the bounds gpui reports, as today. While maximized
/// or fullscreen, the restore size is the last windowed bounds seen.
pub fn record(
    window: &Window,
    bounds: WindowBounds,
    last_windowed: Option<Bounds<Pixels>>,
) -> WindowRecord {
    let state = match bounds {
        WindowBounds::Windowed(_) => WindowState::Windowed,
        WindowBounds::Maximized(_) => WindowState::Maximized,
        WindowBounds::Fullscreen(_) => WindowState::Fullscreen,
    };
    let restore = match state {
        WindowState::Windowed => x11_place::real_bounds(window)
            .unwrap_or_else(|| match bounds {
                WindowBounds::Windowed(b) => b,
                _ => bounds.get_bounds(),
            }),
        _ => last_windowed.unwrap_or_else(|| bounds.get_bounds()),
    };
    WindowRecord {
        x: f32::from(restore.origin.x),
        y: f32::from(restore.origin.y),
        width: f32::from(restore.size.width),
        height: f32::from(restore.size.height),
        state,
    }
}

/// The placing's log line: the wanted rectangle, the one obtained —
/// `None` when the window could not be measured, logged as "not
/// measured" — and the number of corrections: one line on stderr,
/// appended to `~/.local/state/dsh-app/place.log`, which keeps the
/// last 20 lines.
pub fn log_place(wanted: x11_place::Rect, got: Option<x11_place::Rect>, corrections: u32) {
    let got = match got {
        Some(got) => format!(
            "{} x {} at ({}, {})",
            got.w, got.h, got.x, got.y
        ),
        None => "not measured".to_string(),
    };
    let line = format!(
        "place: wanted {} x {} at ({}, {}), got {got}, corrections {}",
        wanted.w, wanted.h, wanted.x, wanted.y,
        corrections
    );
    eprintln!("{line}");
    let Some(dir) = state_dir() else {
        return;
    };
    let path = dir.join("place.log");
    let mut lines: Vec<String> = std::fs::read_to_string(&path)
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default();
    lines.push(line);
    // The last 20 lines only.
    const KEEP: usize = 20;
    if lines.len() > KEEP {
        lines.drain(..lines.len() - KEEP);
    }
    if let Err(e) = std::fs::write(&path, lines.join("\n") + "\n") {
        eprintln!("window_state: cannot write place.log: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::{
        load_in, save_in, startup_bounds, WindowRecord, WindowState, WindowBounds,
    };
    use gpui::{point, px, size, Bounds};

    /// A temp folder that removes itself when the test ends, even on
    /// failure.
    struct TempFolder(std::path::PathBuf);

    impl TempFolder {
        fn new(path: std::path::PathBuf) -> Self {
            TempFolder(path)
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for TempFolder {
        type Target = std::path::PathBuf;
        fn deref(&self) -> &std::path::PathBuf {
            &self.0
        }
    }

    impl AsRef<std::path::Path> for TempFolder {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl AsRef<std::ffi::OsStr> for TempFolder {
        fn as_ref(&self) -> &std::ffi::OsStr {
            self.0.as_os_str()
        }
    }

    /// A fresh temporary state directory for one test: the name carries the
    /// nanoseconds of the clock, so a folder left by an old run never
    /// collides.
    fn temp_dir(tag: &str) -> TempFolder {
        let dir = std::env::temp_dir().join(format!(
            "dsh-app-window-state-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempFolder::new(dir)
    }

    /// One monitor at the origin, 1920 x 1080 — what the tests judge the
    /// saved window against.
    const MONITORS: [(f32, f32, f32, f32); 1] = [(0., 0., 1920., 1080.)];

    /// A sentinel default: any bounds the real default is not, so a test
    /// can tell the two apart.
    fn default_bounds() -> WindowBounds {
        WindowBounds::Windowed(Bounds::new(
            point(px(11.), px(22.)),
            size(px(33.), px(44.)),
        ))
    }

    /// A save and a load give the same bounds and state.
    #[test]
    fn a_save_and_a_load_give_the_same_bounds_and_state() {
        let dir = temp_dir("roundtrip");
        let record = WindowRecord {
            x: 120.,
            y: 80.,
            width: 960.,
            height: 700.,
            state: WindowState::Maximized,
        };
        save_in(&dir, &record).unwrap();
        // The file sits beside its temporary sibling, under the state dir.
        assert!(dir.join("window.json").is_file());
        assert_eq!(load_in(&dir), Some(record));
    }

    /// A broken file gives the default: the load finds nothing, and the
    /// start opens with the default.
    #[test]
    fn a_broken_file_gives_the_default() {
        let dir = temp_dir("broken");
        std::fs::write(dir.join("window.json"), "{ not json").unwrap();
        assert_eq!(load_in(&dir), None);
        assert_eq!(startup_bounds(None, &MONITORS, default_bounds()), default_bounds());
        // A missing file gives the default too.
        let dir = temp_dir("missing");
        assert_eq!(load_in(&dir), None);
        assert_eq!(startup_bounds(None, &MONITORS, default_bounds()), default_bounds());
    }

    /// A tiny size gives the default: under 600 x 400 the window opens
    /// with the default; at the size, on a monitor, it opens as saved.
    #[test]
    fn a_tiny_size_gives_the_default() {
        let tiny = WindowRecord {
            x: 100.,
            y: 100.,
            width: 400.,
            height: 300.,
            state: WindowState::Windowed,
        };
        assert_eq!(
            startup_bounds(Some(tiny), &MONITORS, default_bounds()),
            default_bounds()
        );
        let at_the_size = WindowRecord {
            x: 100.,
            y: 100.,
            width: 600.,
            height: 400.,
            state: WindowState::Windowed,
        };
        assert_eq!(
            startup_bounds(Some(at_the_size), &MONITORS, default_bounds()),
            WindowBounds::Windowed(Bounds::new(
                point(px(100.), px(100.)),
                size(px(600.), px(400.))
            ))
        );
    }

    /// A place outside the monitors gives the default: less than 100 x
    /// 100 px of the window on a monitor — nowhere near, or a sliver —
    /// opens with the default; a real overlap opens as saved.
    #[test]
    fn a_place_outside_the_monitors_gives_the_default() {
        let nowhere = WindowRecord {
            x: 5000.,
            y: 5000.,
            width: 960.,
            height: 700.,
            state: WindowState::Windowed,
        };
        assert_eq!(
            startup_bounds(Some(nowhere), &MONITORS, default_bounds()),
            default_bounds()
        );
        let sliver = WindowRecord {
            x: 1870.,
            y: 0.,
            width: 960.,
            height: 700.,
            state: WindowState::Windowed,
        };
        assert_eq!(
            startup_bounds(Some(sliver), &MONITORS, default_bounds()),
            default_bounds()
        );
        let saved = WindowRecord {
            x: 1820.,
            y: 0.,
            width: 960.,
            height: 700.,
            state: WindowState::Windowed,
        };
        assert_eq!(
            startup_bounds(Some(saved), &MONITORS, default_bounds()),
            WindowBounds::Windowed(Bounds::new(
                point(px(1820.), px(0.)),
                size(px(960.), px(700.))
            ))
        );
    }
}