//! The window layout preferences (sidebar task step 3): the reading
//! column's text width, the sidebar width and the file panel's width, saved
//! in `~/.local/state/dsh-app/layout.json` when a drag ends. Written
//! atomically — a temporary file renamed into place, the way
//! [`super::last_folder`] does it — so a crash mid-write leaves the old
//! memory in place. A missing or corrupt file means defaults: the app never
//! fails to start over a layout file.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The saved layout: the reading column's text width, the sidebar width and
/// the file panel's width, in pixels. `None` means no saved preference — the
/// default shows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Layout {
    #[serde(
        default,
        rename = "readingWidth",
        skip_serializing_if = "Option::is_none"
    )]
    pub reading_width: Option<f32>,
    #[serde(
        default,
        rename = "sidebarWidth",
        skip_serializing_if = "Option::is_none"
    )]
    pub sidebar_width: Option<f32>,
    #[serde(
        default,
        rename = "filePanelWidth",
        skip_serializing_if = "Option::is_none"
    )]
    pub file_panel_width: Option<f32>,
}

/// The state directory: `~/.local/state/dsh-app`. `None` when HOME is not
/// set — then nothing is remembered and the defaults show.
fn state_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| {
        Path::new(&home)
            .join(".local")
            .join("state")
            .join("dsh-app")
    })
}

/// Load the layout from `dir`: a missing file, JSON that does not parse, or
/// a width that is not a finite positive number falls back to the default
/// (`None`) for that one field, never for the whole file.
pub fn load_in(dir: &Path) -> Layout {
    let Ok(text) = std::fs::read_to_string(dir.join("layout.json")) else {
        return Layout::default();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Layout::default();
    };
    Layout {
        reading_width: sane_width(value.get("readingWidth")),
        sidebar_width: sane_width(value.get("sidebarWidth")),
        file_panel_width: sane_width(value.get("filePanelWidth")),
    }
}

/// A width that can drive the layout: finite and positive. Everything else
/// (absent, null, a string, zero, a negative, NaN, infinity) is no
/// preference.
fn sane_width(value: Option<&Value>) -> Option<f32> {
    let n = value.and_then(Value::as_f64)?;
    if n.is_finite() && n > 0.0 {
        Some(n as f32)
    } else {
        None
    }
}

/// The saved layout from the real state directory, best effort: a missing
/// directory or an unreadable file leaves the defaults.
pub fn load() -> Layout {
    match state_dir() {
        Some(dir) => load_in(&dir),
        None => Layout::default(),
    }
}

/// Save `layout` into `dir` atomically: written to a temporary name first
/// and renamed into place, so a crash mid-write leaves the old memory in
/// place. Best effort: a failure says nothing and the next save retries.
pub fn save_in(dir: &Path, layout: &Layout) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = serde_json::to_string_pretty(layout)?;
    let tmp = dir.join(format!("layout.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, dir.join("layout.json"))
}

/// Save `layout` to the real state directory, best effort.
pub fn save(layout: &Layout) {
    if let Some(dir) = state_dir() {
        let _ = save_in(&dir, layout);
    }
}

#[cfg(test)]
mod tests {
    use super::{Layout, load_in, save_in};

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

    /// A fresh temporary directory for one test: the name carries the
    /// nanoseconds of the clock, so a folder left by an old run never
    /// collides.
    fn temp_dir(tag: &str) -> TempFolder {
        let dir = std::env::temp_dir().join(format!(
            "dsh-app-layout-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempFolder::new(dir)
    }

    /// A saved layout reads back exactly, and the file sits beside its
    /// temporary siblings under the state dir.
    #[test]
    fn a_saved_layout_reads_back() {
        let dir = temp_dir("roundtrip");
        let layout = Layout {
            reading_width: Some(812.5),
            sidebar_width: Some(320.0),
            file_panel_width: Some(500.0),
        };
        save_in(&dir, &layout).unwrap();
        assert_eq!(load_in(&dir), layout);
        assert!(dir.join("layout.json").is_file());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "the temporary file must be renamed away");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A missing file means defaults.
    #[test]
    fn a_missing_file_means_defaults() {
        let dir = temp_dir("missing");
        assert_eq!(load_in(&dir), Layout::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A corrupt file means defaults, never a panic.
    #[test]
    fn a_corrupt_file_means_defaults() {
        let dir = temp_dir("corrupt");
        std::fs::write(dir.join("layout.json"), "{not json at all").unwrap();
        assert_eq!(load_in(&dir), Layout::default());
        std::fs::write(dir.join("layout.json"), "[1,2,3]").unwrap();
        assert_eq!(load_in(&dir), Layout::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// One field of a hand-edited file reads, the other stays default; a
    /// width that is not a finite positive number is no preference.
    #[test]
    fn a_partial_or_nonsense_file_keeps_the_defaults() {
        let dir = temp_dir("partial");
        std::fs::write(
            dir.join("layout.json"),
            r#"{"sidebarWidth": 350.0, "readingWidth": -12}"#,
        )
        .unwrap();
        let layout = load_in(&dir);
        assert_eq!(layout.sidebar_width, Some(350.0));
        assert_eq!(layout.reading_width, None, "a negative width is nonsense");
        std::fs::write(
            dir.join("layout.json"),
            r#"{"readingWidth": 900.0, "sidebarWidth": null}"#,
        )
        .unwrap();
        let layout = load_in(&dir);
        assert_eq!(layout.reading_width, Some(900.0));
        assert_eq!(layout.sidebar_width, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}