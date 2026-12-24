//! Settings part 1 (Juan 2026-12-24): the new-session defaults and the look
//! preferences, saved in `~/.local/state/dsh-app/settings.json` the moment a
//! choice is clicked. Written atomically — a temporary file renamed into
//! place, the way [`super::layout`] and [`super::last_folder`] do it — so a
//! crash mid-write leaves the old memory in place. A missing file, JSON that
//! does not parse, or a value outside the allowed set falls back to the
//! default for that one field, never for the whole file; the app never fails
//! to start over a settings file.
//!
//! Under `cfg(test)` the view starts from the defaults and neither reads nor
//! writes the real file: [`load`] returns [`Settings::default`] and [`save`]
//! does nothing, while [`load_in`] / [`save_in`] stay real so the round-trip
//! test can use a temporary directory.
//!
//! The settings panel itself lives here too ([`panel`]): a card over the chat
//! column with the sidebar and the title bar still visible.

use std::path::Path;

use serde::Serialize;

use super::*;

/// The saved settings. `effort`, `auto_approve` and `folder` decide what a
/// new session starts with; `text_size`, the reading width (stored in
/// [`super::layout`], not here) and `wallpaper` decide how the window looks.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Settings {
    /// The reasoning effort a new session starts with: `low`, `high` or
    /// `xhigh`. A command-line `--effort` still wins.
    pub(crate) effort: String,
    /// The permission a new session starts with: `false` asks, `true`
    /// auto-approves the task's commands.
    #[serde(rename = "autoApprove")]
    pub(crate) auto_approve: bool,
    /// The folder a new session starts in. Absent means the last folder used
    /// (today's behaviour); a path means always that folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) folder: Option<String>,
    /// The conversation text size in px: 15, 16, 17, 18 or 20.
    #[serde(rename = "textSize")]
    pub(crate) text_size: u32,
    /// How dark the image is behind the window: `soft`, `medium` or `dark`.
    pub(crate) wallpaper: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            effort: super::DEFAULT_NEW_SESSION_EFFORT.to_string(),
            auto_approve: false,
            folder: None,
            text_size: 17,
            wallpaper: "medium".to_string(),
        }
    }
}

/// The state directory: `~/.local/state/dsh-app`. `None` when HOME is not
/// set — then nothing is remembered and the defaults show. Only the real
/// load and save use it; under `cfg(test)` they never touch the file.
#[cfg(not(test))]
fn state_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| {
        Path::new(&home)
            .join(".local")
            .join("state")
            .join("dsh-app")
    })
}

/// Load the settings from `dir`: a missing file, JSON that does not parse, or
/// a value outside the allowed set falls back to the default for that one
/// field, never for the whole file.
pub fn load_in(dir: &Path) -> Settings {
    let Ok(text) = std::fs::read_to_string(dir.join("settings.json")) else {
        return Settings::default();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Settings::default();
    };
    Settings {
        effort: sane_effort(value.get("effort")),
        auto_approve: sane_bool(value.get("autoApprove")),
        folder: sane_folder(value.get("folder")),
        text_size: sane_text_size(value.get("textSize")),
        wallpaper: sane_wallpaper(value.get("wallpaper")),
    }
}

/// An effort value the selector offers. Anything else is the default.
fn sane_effort(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "low" | "high" | "xhigh"))
        .unwrap_or("high")
        .to_string()
}

/// A boolean; anything that is not one is the default (`false`).
fn sane_bool(value: Option<&Value>) -> bool {
    value.and_then(Value::as_bool).unwrap_or(false)
}

/// A folder path: a non-empty string, else no preference (last folder used).
fn sane_folder(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// A text size the row offers. Anything else is the default.
fn sane_text_size(value: Option<&Value>) -> u32 {
    value
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| matches!(n, 15 | 16 | 17 | 18 | 20))
        .unwrap_or(17)
}

/// A wallpaper choice the row offers. Anything else is the default.
fn sane_wallpaper(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "soft" | "medium" | "dark"))
        .unwrap_or("medium")
        .to_string()
}

/// The saved settings from the real state directory, best effort. Under
/// `cfg(test)` the view starts from the defaults and never reads the file.
#[cfg(not(test))]
pub fn load() -> Settings {
    match state_dir() {
        Some(dir) => load_in(&dir),
        None => Settings::default(),
    }
}

/// Save `settings` to the real state directory, best effort. Under `cfg(test)`
/// this does nothing: the tests never write the real file.
#[cfg(not(test))]
pub fn save(settings: &Settings) {
    if let Some(dir) = state_dir() {
        let _ = save_in(&dir, settings);
    }
}

/// Under `cfg(test)` the view starts from the defaults.
#[cfg(test)]
pub fn load() -> Settings {
    Settings::default()
}

/// Under `cfg(test)` nothing is written to the real file.
#[cfg(test)]
pub fn save(_settings: &Settings) {}

/// Save `settings` into `dir` atomically: written to a temporary name first
/// and renamed into place, so a crash mid-write leaves the old memory in
/// place. Best effort: a failure says nothing and the next save retries.
pub fn save_in(dir: &Path, settings: &Settings) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = serde_json::to_string_pretty(settings)?;
    let tmp = dir.join(format!("settings.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, dir.join("settings.json"))
}

// ---------------------------------------------------------------------------
// The settings panel (settings.rs, as the task requires)
// ---------------------------------------------------------------------------

/// What a choice click does. Each variant carries the value it applies, so
/// the panel's click closures stay `Copy` and `'static`.
#[derive(Debug, Clone, Copy)]
pub enum SettingAction {
    /// Set the new-session effort.
    Effort(&'static str),
    /// Set the new-session permission.
    AutoApprove(bool),
    /// Go back to the last folder used.
    FolderLast,
    /// Open the folder picker and pin the chosen folder.
    FolderPick,
    /// Set the conversation text size.
    TextSize(u32),
    /// Set the reading width.
    ReadingWidth(f32),
    /// Set the wallpaper darkness.
    Wallpaper(&'static str),
}

/// The panel over the chat column: the sidebar and the title bar stay
/// visible. Centred, at most 860 px wide, 32 px of margin around it; it
/// scrolls when the window is short.
pub fn panel(
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> gpui::Stateful<Div> {
    div()
        .id("settings-overlay")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .flex_col()
        .justify_center()
        .items_center()
        .p(px(32.))
        .overflow_y_scroll()
        .child(card(view, weak, probe))
}

/// The card: radius 16, `#02060A` at alpha `0xF2`, a 1 px `#124752` border,
/// a `#22E4F2` alpha `0x2E` shadow with 14 px blur.
fn card(
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> gpui::Stateful<Div> {
    let fill = Hsla::from(rgb(0x02060A)).alpha(0xF2 as f32 / 255.);
    let glow = theme::nn_start_card_focus_glow();
    let mut card = div()
        .id("settings-panel")
        .max_w(px(860.))
        .w_full()
        .flex_shrink_0()
        // Capped to the chat column's height so a short window scrolls the
        // rows inside the card instead of the card overflowing the column.
        .max_h_full()
        .overflow_y_scroll()
        .rounded(px(16.))
        .bg(fill)
        .border_1()
        .border_color(theme::nn_start_card_border())
        .shadow(vec![BoxShadow::new(px(0.), px(0.), glow).blur_radius(px(14.))])
        .p(px(24.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("settings-panel".into(), bounds);
            }
        })
        .child(title_row(weak))
        .child(section_header("New sessions"))
        .child(row(
            weak,
            "Effort",
            "How much the model reasons before it acts.",
            effort_choices(weak, view),
        ))
        .child(row(
            weak,
            "Permission",
            "Auto approves the commands of a task by itself.",
            permission_choices(weak, view),
        ));
    // The folder row plus the pinned path under it when "Always this one".
    let folder_row = row(
        weak,
        "Folder",
        "Where a new session starts.",
        folder_choices(weak, view),
    );
    card = match view.settings.folder.as_deref().filter(|p| !p.is_empty()) {
        Some(path) => card.child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .child(folder_row)
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(theme::nn_dim_ink())
                        .pt(px(4.))
                        .whitespace_nowrap()
                        .child(path.to_string()),
                ),
        ),
        None => card.child(folder_row),
    };
    card.child(section_header("Look"))
        .child(row(
            weak,
            "Text size",
            "The text of the conversation.",
            text_size_choices(weak, view),
        ))
        .child(row(
            weak,
            "Reading width",
            "How wide the text runs.",
            reading_width_choices(weak, view),
        ))
        .child(row(
            weak,
            "Wallpaper",
            "How dark the image is behind the window.",
            wallpaper_choices(weak, view),
        ))
}

/// The title row: "Settings" at 28 px bold and a close button at the right.
fn title_row(weak: &WeakEntity<ChatView>) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .pb(px(12.))
        .child(
            div()
                .text_size(px(28.))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::nn_ink())
                .child("Settings"),
        )
        .child(
            div()
                .id("settings-close")
                .cursor_pointer()
                .rounded(px(8.))
                .px(px(10.))
                .py(px(6.))
                .text_size(px(16.))
                .text_color(theme::nn_dim_ink())
                .on_click({
                    let weak = weak.clone();
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak.upgrade() {
                            view.update(cx, |view, cx| {
                                view.settings_open = false;
                                cx.notify();
                            });
                        }
                    }
                })
                .child("✕"),
        )
}

/// A section heading: 20 px bold in `nn_cyan`.
fn section_header(title: &'static str) -> Div {
    div()
        .text_size(px(20.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::nn_cyan())
        .pt(px(12.))
        .pb(px(6.))
        .child(title)
}

/// One setting row: the name (17 px bold) and the explanation (15 px
/// `nn_dim_ink`) at the left, the choices at the right.
fn row(
    _weak: &WeakEntity<ChatView>,
    name: &'static str,
    explanation: &'static str,
    choices: Vec<gpui::Stateful<Div>>,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .py(px(8.))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(17.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::nn_ink())
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(15.))
                        .text_color(theme::nn_dim_ink())
                        .child(explanation),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .flex_shrink_0()
                .children(choices),
        )
}

/// One choice button: radius 8, `#02060A` fill, `#124752` border and
/// `nn_dim_ink` text; the chosen one takes `accent` for border and text and
/// `accent` at alpha `0x14` for the fill. A click applies the action and
/// saves the file at once.
fn choice(
    weak: &WeakEntity<ChatView>,
    id: String,
    label: &str,
    chosen: bool,
    accent: Hsla,
    action: SettingAction,
) -> gpui::Stateful<Div> {
    let (border, text, bg) = if chosen {
        (
            accent,
            accent,
            accent.alpha(0x14 as f32 / 255.),
        )
    } else {
        (
            theme::nn_start_card_border(),
            theme::nn_dim_ink(),
            Hsla::from(rgb(0x02060A)),
        )
    };
    div()
        .id(id)
        .cursor_pointer()
        .rounded(px(8.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .px(px(12.))
        .py(px(6.))
        .text_size(px(14.))
        .text_color(text)
        .whitespace_nowrap()
        .on_click({
            let weak = weak.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |view, cx| match action {
                        SettingAction::Effort(effort) => view.settings_set_effort(effort, cx),
                        SettingAction::AutoApprove(auto) => {
                            view.settings_set_auto_approve(auto, cx)
                        }
                        SettingAction::FolderLast => view.settings_set_folder_last(cx),
                        SettingAction::FolderPick => view.settings_pick_folder(cx),
                        SettingAction::TextSize(size) => view.settings_set_text_size(size, cx),
                        SettingAction::ReadingWidth(width) => {
                            view.settings_set_reading_width(width, cx)
                        }
                        SettingAction::Wallpaper(wallpaper) => {
                            view.settings_set_wallpaper(wallpaper, cx)
                        }
                    });
                }
            }
        })
        .child(label.to_string())
}

/// The effort choices: Low, High, xHigh. The chosen one wears the effort's
/// own colour.
fn effort_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    super::EFFORT_CHOICES
        .iter()
        .map(|(label, value)| {
            let chosen = view.settings.effort == *value;
            let accent = theme::nn_effort_color(value);
            choice(
                weak,
                format!("settings-effort-{value}"),
                label,
                chosen,
                accent,
                SettingAction::Effort(if *value == "low" {
                    "low"
                } else if *value == "high" {
                    "high"
                } else {
                    "xhigh"
                }),
            )
        })
        .collect()
}

/// The permission choices: Ask, Auto.
fn permission_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    [("Ask", false), ("Auto", true)]
        .iter()
        .map(|(label, auto)| {
            choice(
                weak,
                format!("settings-permission-{auto}"),
                label,
                view.settings.auto_approve == *auto,
                theme::nn_cyan(),
                SettingAction::AutoApprove(*auto),
            )
        })
        .collect()
}

/// The folder choices: Last used, Always this one (the second opens the
/// picker).
fn folder_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    let last = view.settings.folder.is_none();
    vec![
        choice(
            weak,
            "settings-folder-last".into(),
            "Last used",
            last,
            theme::nn_cyan(),
            SettingAction::FolderLast,
        ),
        choice(
            weak,
            "settings-folder-pick".into(),
            "Always this one",
            !last,
            theme::nn_cyan(),
            SettingAction::FolderPick,
        ),
    ]
}

/// The text size choices: 15, 16, 17, 18, 20.
fn text_size_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    [15u32, 16, 17, 18, 20]
        .iter()
        .map(|size| {
            choice(
                weak,
                format!("settings-text-size-{size}"),
                &size.to_string(),
                view.settings.text_size == *size,
                theme::nn_cyan(),
                SettingAction::TextSize(*size),
            )
        })
        .collect()
}

/// The reading width choices: Narrow 760, Medium 960, Wide 1200. A dragged
/// width matches none, so none shows as chosen.
fn reading_width_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    [("Narrow", 760.0f32), ("Medium", 960.0), ("Wide", 1200.0)]
        .iter()
        .map(|(label, width)| {
            choice(
                weak,
                format!("settings-reading-width-{width}"),
                label,
                view.reading_width_pref == Some(*width),
                theme::nn_cyan(),
                SettingAction::ReadingWidth(*width),
            )
        })
        .collect()
}

/// The wallpaper choices: Soft, Medium, Dark.
fn wallpaper_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    [("Soft", "soft"), ("Medium", "medium"), ("Dark", "dark")]
        .iter()
        .map(|(label, value)| {
            choice(
                weak,
                format!("settings-wallpaper-{value}"),
                label,
                view.settings.wallpaper == *value,
                theme::nn_cyan(),
                SettingAction::Wallpaper(if *value == "soft" {
                    "soft"
                } else if *value == "medium" {
                    "medium"
                } else {
                    "dark"
                }),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Settings, load_in, save_in};

    /// A fresh temporary directory for one test.
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dsh-app-settings-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The settings file round-trips — a saved settings reads back exactly
    /// and the temporary file is renamed away — and a bad value falls back
    /// to the default for its field only, the rest of the file still reading.
    #[test]
    fn the_settings_file_round_trips_and_bad_values_fall_back_per_field() {
        // A saved settings file reads back exactly.
        let dir = temp_dir("roundtrip");
        let settings = Settings {
            effort: "low".to_string(),
            auto_approve: true,
            folder: Some("/tmp/some folder".to_string()),
            text_size: 20,
            wallpaper: "dark".to_string(),
        };
        save_in(&dir, &settings).unwrap();
        assert_eq!(load_in(&dir), settings);
        assert!(dir.join("settings.json").is_file());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "the temporary file must be renamed away");
        std::fs::remove_dir_all(&dir).unwrap();

        // A bad value falls back to the default for its field only: the rest
        // of the file still reads.
        let dir = temp_dir("bad");
        std::fs::write(
            dir.join("settings.json"),
            r#"{"effort": "extreme", "autoApprove": true, "textSize": 19, "wallpaper": "neon"}"#,
        )
        .unwrap();
        let settings = load_in(&dir);
        assert_eq!(settings.effort, "high", "an unknown effort is the default");
        assert!(settings.auto_approve, "a good value still reads");
        assert_eq!(settings.text_size, 17, "19 is not on the row");
        assert_eq!(settings.wallpaper, "medium", "neon is not on the row");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}