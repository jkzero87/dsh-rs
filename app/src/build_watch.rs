//! The build watch (Juan 2026-12-31): when the window opens it keeps the
//! path, size and modified time of its own executable and of the dsh-rs
//! binary it starts; every [`BUILD_WATCH_INTERVAL`] it looks at both again,
//! off the main thread. When one differs from the start and has not changed
//! between two looks — the new build has settled — the notice stands: "A new
//! version of Rustia is ready. Close and open it to use it." The `look` logic
//! is pure so a test can feed it states without touching a file.

use std::path::Path;

use super::*;

/// One watched file's state at a look: its path, size and modified time.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileState {
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
}

impl FileState {
    /// Read the file's path, size and modified time; `None` when it cannot
    /// be read (missing, no metadata, no mtime).
    pub fn read(path: &Path) -> Option<FileState> {
        let meta = std::fs::metadata(path).ok()?;
        Some(FileState {
            path: path.to_path_buf(),
            size: meta.len(),
            modified: meta.modified().ok()?,
        })
    }
}

/// One watched file: its path, the state at the window's opening, and the
/// last look. [`FileWatch::look_at`] is pure — a test feeds it states.
struct FileWatch {
    path: PathBuf,
    start: Option<FileState>,
    last: Option<FileState>,
}

impl FileWatch {
    fn new(path: PathBuf) -> Self {
        let start = FileState::read(&path);
        FileWatch {
            path,
            start,
            last: None,
        }
    }

    /// One look: `true` when the file differs from the start and the two
    /// looks agree — it has settled away from the start.
    fn look_at(&mut self, now: Option<FileState>) -> bool {
        let changed = match (&now, &self.start) {
            (Some(now), Some(start)) => now != start,
            _ => false,
        };
        let steady = match (&now, &self.last) {
            (Some(now), Some(last)) => now == last,
            _ => false,
        };
        self.last = now;
        changed && steady
    }
}

/// The notice the build watch stands.
pub const NOTICE: &str = "A new version of Rustia is ready. Close and open it to use it.";

/// The watch of the two files: the window's own executable and the dsh-rs
/// binary it starts.
pub struct BuildWatch {
    exe: FileWatch,
    server: FileWatch,
}

impl BuildWatch {
    /// The baseline at the window's opening: the two paths, read as they
    /// are now.
    pub fn baseline(exe: PathBuf, server: PathBuf) -> Self {
        BuildWatch {
            exe: FileWatch::new(exe),
            server: FileWatch::new(server),
        }
    }

    /// Nothing watched: no path, no start — a look never fires. The view
    /// opens with this; `main` replaces it with the real baseline.
    pub fn none() -> Self {
        BuildWatch {
            exe: FileWatch {
                path: PathBuf::new(),
                start: None,
                last: None,
            },
            server: FileWatch {
                path: PathBuf::new(),
                start: None,
                last: None,
            },
        }
    }

    /// The two watched paths, so the loop can read them off the main
    /// thread.
    pub fn paths(&self) -> (PathBuf, PathBuf) {
        (self.exe.path.clone(), self.server.path.clone())
    }

    /// One look at both files: the notice when one differs from its start
    /// and the two looks of it agree.
    pub fn look(&mut self, exe: Option<FileState>, server: Option<FileState>) -> Option<String> {
        let exe_hit = self.exe.look_at(exe);
        let server_hit = self.server.look_at(server);
        if exe_hit || server_hit {
            Some(NOTICE.to_string())
        } else {
            None
        }
    }
}

/// The 2026-12-31 task: the build watch's period — one look every 30
/// seconds, off the main thread.
const BUILD_WATCH_INTERVAL: Duration = Duration::from_secs(30);

impl ChatView {
    /// The build watch's loop (Juan 2026-12-31): every 30 seconds it reads
    /// the two files on the background executor and asks the watch; when a
    /// new build has settled it stands the notice over the text box. The
    /// loop exits when the view goes away.
    pub(super) fn start_build_watch(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(BUILD_WATCH_INTERVAL).await;
                let Some((exe_path, server_path)) =
                    this.update(cx, |view, _| view.build_watch.paths()).ok()
                else {
                    return;
                };
                let exe = cx
                    .background_executor()
                    .spawn(async move { FileState::read(&exe_path) })
                    .await;
                let server = cx
                    .background_executor()
                    .spawn(async move { FileState::read(&server_path) })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if let Some(text) = view.build_watch.look(exe, server) {
                        notices::set(&mut view.build_notice, text);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{BuildWatch, FileState, NOTICE};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    /// A state at a path: the size and the modified time (the test's only
    /// levers — the path is the same file).
    fn state(path: &str, size: u64, secs: u64) -> FileState {
        FileState {
            path: PathBuf::from(path),
            size,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(secs),
        }
    }

    /// A watch of two files at the same path, for a one-file test.
    fn watch(start: FileState) -> BuildWatch {
        BuildWatch {
            exe: super::FileWatch {
                path: start.path.clone(),
                start: Some(start),
                last: None,
            },
            server: super::FileWatch {
                path: PathBuf::from("/none"),
                start: None,
                last: None,
            },
        }
    }

    /// The 2026-12-31 task: a replaced file shows the build notice after
    /// two equal looks, not while it is still changing.
    #[test]
    fn build_watch_shows_the_notice_after_two_equal_looks() {
        let mut watch = watch(state("/fake/dsh-rs", 100, 0));
        // A look that equals the start: no notice.
        assert_eq!(watch.look(Some(state("/fake/dsh-rs", 100, 0)), None), None);
        // The file is replaced — the first look of the new size: no notice.
        assert_eq!(
            watch.look(Some(state("/fake/dsh-rs", 200, 1)), None),
            None
        );
        // Still changing — a third size: no notice.
        assert_eq!(
            watch.look(Some(state("/fake/dsh-rs", 300, 2)), None),
            None
        );
        // Two equal looks of the replaced file: the notice.
        assert_eq!(
            watch.look(Some(state("/fake/dsh-rs", 300, 2)), None),
            Some(NOTICE.to_string())
        );
    }

    /// The server file is watched too: a change there shows the notice.
    #[test]
    fn build_watch_watches_the_server_file_as_well() {
        let mut watch = BuildWatch {
            exe: super::FileWatch {
                path: PathBuf::from("/exe"),
                start: Some(state("/exe", 100, 0)),
                last: None,
            },
            server: super::FileWatch {
                path: PathBuf::from("/srv"),
                start: Some(state("/srv", 100, 0)),
                last: None,
            },
        };
        // The exe changes and settles: the notice.
        assert_eq!(watch.look(None, Some(state("/srv", 100, 0))), None);
        assert_eq!(
            watch.look(Some(state("/exe", 200, 1)), Some(state("/srv", 100, 0))),
            None
        );
        assert_eq!(
            watch.look(Some(state("/exe", 200, 1)), Some(state("/srv", 100, 0))),
            Some(NOTICE.to_string())
        );
    }
}