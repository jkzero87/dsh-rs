//! The model menu's lines (Juan 2027-01-01 task): one line per model of
//! [`crate::model_list::list`], for the menu the model control opens.
//! Pure: no file, no state — the caller passes the models, the model in
//! use and the flags, and the lines come out.

use std::path::PathBuf;

use crate::model_list::ModelEntry;

/// One line of the menu: the label the item shows, the model's path and
/// why the item cannot be picked (`None` when it can).
pub struct ModelLine {
    pub label: String,
    pub path: PathBuf,
    pub blocked: Option<&'static str>,
}

/// The menu's lines, one per model, in the order of the list.
///
/// - `up` false (the model is off): "Start NAME" for every model.
/// - `up` true: "Change to NAME" for every model except the loaded one —
///   the entry whose file name equals `loaded_file` — which keeps its
///   name alone, the menu still showing every model of the list.
/// - `blocked`: "A task is running" when `busy`; else "The file is not
///   there" when the model's file is not on disk; else `None`.
pub fn model_lines(
    models: &[ModelEntry],
    loaded_file: Option<&str>,
    up: bool,
    busy: bool,
) -> Vec<ModelLine> {
    models
        .iter()
        .map(|model| {
            let loaded = up
                && loaded_file.is_some_and(|file| {
                    model
                        .path
                        .file_name()
                        .and_then(|name| name.to_str())
                        == Some(file)
                });
            let label = if !up {
                format!("Start {}", model.name)
            } else if loaded {
                model.name.clone()
            } else {
                format!("Change to {}", model.name)
            };
            let blocked = if busy {
                Some("A task is running")
            } else if !model.exists {
                Some("The file is not there")
            } else {
                None
            };
            ModelLine {
                label,
                path: model.path.clone(),
                blocked,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One entry with a fake path — the tests touch no file at all.
    fn entry(path: &str, name: &str, exists: bool) -> ModelEntry {
        ModelEntry {
            path: PathBuf::from(path),
            name: name.to_string(),
            exists,
        }
    }

    /// The model off: every line offers the start, nothing blocked.
    #[test]
    fn the_model_off_menu_offers_the_starts() {
        let models = vec![
            entry("/fake-home/models/Swift-35B.gguf", "Swift", true),
            entry("/fake-home/models/qwen4-35b-a3b.gguf", "qwen4-35b", true),
        ];
        let lines = model_lines(&models, None, false, false);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].label, "Start Swift");
        assert_eq!(lines[1].label, "Start qwen4-35b");
        assert_eq!(
            lines[0].path,
            PathBuf::from("/fake-home/models/Swift-35B.gguf")
        );
        assert_eq!(lines[1].path, PathBuf::from("/fake-home/models/qwen4-35b-a3b.gguf"));
        assert_eq!(lines[0].blocked, None);
        assert_eq!(lines[1].blocked, None);
    }

    /// Swift loaded: the loaded entry keeps its name alone, the rest
    /// offer the change; the loaded one is the entry whose file name
    /// equals `loaded_file`.
    #[test]
    fn swift_loaded_keeps_its_name_and_the_rest_offer_the_change() {
        let models = vec![
            entry("/fake-home/models/Swift-35B.gguf", "Swift", true),
            entry("/fake-home/models/qwen4-35b-a3b.gguf", "qwen4-35b", true),
        ];
        let lines = model_lines(&models, Some("Swift-35B.gguf"), true, false);
        assert_eq!(lines[0].label, "Swift", "the loaded model keeps its name");
        assert_eq!(lines[1].label, "Change to qwen4-35b");
        assert_eq!(lines[0].blocked, None);
        assert_eq!(lines[1].blocked, None);
        // A file name that matches no entry: every line offers the change.
        let lines = model_lines(&models, Some("other.gguf"), true, false);
        assert_eq!(lines[0].label, "Change to Swift");
        assert_eq!(lines[1].label, "Change to qwen4-35b");
    }

    /// Busy: every line is blocked with "A task is running", the busy
    /// line wins over the missing file.
    #[test]
    fn busy_blocks_every_line_with_the_task_line() {
        let models = vec![
            entry("/fake-home/models/Swift-35B.gguf", "Swift", true),
            entry("/fake-home/models/qwen4-35b-a3b.gguf", "qwen4-35b", false),
        ];
        let lines = model_lines(&models, Some("Swift-35B.gguf"), true, true);
        assert_eq!(lines[0].blocked, Some("A task is running"));
        assert_eq!(lines[1].blocked, Some("A task is running"));
        let lines = model_lines(&models, None, false, true);
        assert_eq!(lines[0].label, "Start Swift");
        assert_eq!(lines[0].blocked, Some("A task is running"));
    }

    /// A missing file: only its line is blocked, with the file line.
    #[test]
    fn a_missing_file_blocks_its_line() {
        let models = vec![
            entry("/fake-home/models/Swift-35B.gguf", "Swift", true),
            entry("/fake-home/models/qwen4-35b-a3b.gguf", "qwen4-35b", false),
        ];
        let lines = model_lines(&models, None, false, false);
        assert_eq!(lines[0].blocked, None);
        assert_eq!(lines[1].blocked, Some("The file is not there"));
    }

    /// The empty list: no lines, whatever the flags.
    #[test]
    fn an_empty_list_gives_no_lines() {
        assert!(model_lines(&[], None, false, false).is_empty());
        assert!(model_lines(&[], Some("Swift-35B.gguf"), true, true).is_empty());
    }
}