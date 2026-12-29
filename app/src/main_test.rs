// No `use super::*`: globbing the crate root trips a rustc 1.100.0
// recursion limit while expanding `#[test]` (the bin target is fine);
// explicit imports keep the test target building.
use std::time::Instant;

use super::{
    action_under_way, failed_is_out_of_date, format_count, pair_receipt_flags, stop_message,
    FailedKind, ModelAction, WidthDrag, WidthHandle,
};
use crate::cli::{find_pair_above, find_server_above};
use crate::model_control::Engine;
use crate::pair_launch;
use crate::pair_run;
use crate::title_status::ModelState;
use crate::clock::{
    civil_from_days, clock_label, elapsed_label, idle_worked_label, local_day_number,
    local_utc_offset_secs, worked_label,
};
use crate::commands::{classify_send, is_unknown_command,
                      named_repo_path, repo_warning, SendKind};
use crate::sidebar::{end_mark, folder_display, sidebar_group, split_label_prefix,
                     SidebarGroup};
use crate::widths::{apply_width_drag, resolve_reading_width,
                    resolve_sidebar_width};

/// A temp folder that removes itself when the test ends, even on failure.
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

/// The nanoseconds of the clock: they keep the folder name unique across
/// runs, so an old leftover never collides with a fresh test.
fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos()
}

// ------------------------------------------------------------------
// Sidebar task step 2: the row helpers. The clock time, the worked
// label, the folder display and the status marks are pure functions;
// the civil date conversion is checked against known dates.
// ------------------------------------------------------------------

#[test]
fn clock_label_shows_hh_mm_for_today_and_yesterday() {
    // 2026-12-22 is local day 20809 at offset 0.
    let today = 20_809;
    // 2026-12-22 18:24 UTC — today.
    assert_eq!(clock_label(1_797_963_840_000, 0, today), "18:24");
    // 2026-12-21 09:05 UTC — yesterday.
    assert_eq!(clock_label(1_797_843_900_000, 0, today), "09:05");
    // The same instant, five hours west (Bogota): 13:24 local.
    assert_eq!(clock_label(1_797_963_840_000, -18_000, today), "13:24");
}

#[test]
fn clock_label_shows_day_and_month_for_older() {
    // 2026-12-18 10:00 UTC is four days before 2026-12-22.
    assert_eq!(clock_label(1_797_588_000_000, 0, 20_809), "18 Dec");
}

#[test]
fn civil_from_days_matches_known_dates() {
    assert_eq!(civil_from_days(0), (1970, 1, 1));
    assert_eq!(civil_from_days(59), (1970, 3, 1));
    // A leap day: 2024-02-29 is day 19782.
    assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    // Today in this audit: 2026-12-22 is day 20809.
    assert_eq!(civil_from_days(20_809), (2026, 12, 22));
}

#[test]
fn worked_label_formats_minutes_and_hours() {
    assert_eq!(worked_label(30_000), None);
    assert_eq!(worked_label(60_000).as_deref(), Some("1m"));
    assert_eq!(worked_label(45 * 60_000).as_deref(), Some("45m"));
    assert_eq!(worked_label(5_100_000).as_deref(), Some("1h 25m"));
    assert_eq!(worked_label(7_200_000).as_deref(), Some("2h"));
}

#[test]
fn idle_worked_label_shows_seconds_under_a_minute() {
    // Dock-polish task STEP 1: under a minute the idle TIME shows whole
    // seconds — "8s" — so a session with a finished turn never shows a dash.
    assert_eq!(idle_worked_label(0), "0s");
    assert_eq!(idle_worked_label(8_000), "8s");
    assert_eq!(idle_worked_label(59_999), "59s");
    // From a minute on it shapes like the row's worked label.
    assert_eq!(idle_worked_label(60_000), "1m");
    assert_eq!(idle_worked_label(45 * 60_000), "45m");
    assert_eq!(idle_worked_label(5_100_000), "1h 25m");
}

#[test]
fn elapsed_label_needs_a_start() {
    assert_eq!(elapsed_label(None), None);
    let started = Instant::now();
    // Dock cells task STEP 2: a running turn under one minute counts in
    // seconds, so a turn that just started shows "0s", never "0m".
    assert_eq!(elapsed_label(Some(started)).as_deref(), Some("0s"));
}

#[test]
fn folder_display_shows_home_for_the_home_directory() {
    let Ok(home) = std::env::var("HOME") else {
        return;
    };
    let home = home.trim_end_matches('/').to_string();
    assert_eq!(folder_display(&home), "home");
    assert_eq!(
        folder_display(&format!("{home}/dsh-rs")),
        "dsh-rs",
        "a subfolder keeps its basename"
    );
}

#[test]
fn end_mark_maps_each_reason_to_a_glyph_and_word() {
    let (glyph, _color, word) = end_mark("completed");
    assert_eq!(glyph, "✓");
    assert_eq!(word, None, "completed keeps the worked time");
    assert_eq!(end_mark("aborted").2, Some("stopped"));
    assert_eq!(end_mark("error").2, Some("failed"));
    assert_eq!(end_mark("max-tokens").2, Some("cut"));
    assert_eq!(end_mark("step-limit").2, Some("cut"));
    assert_eq!(end_mark("open").2, Some("interrupted"));
    assert_eq!(end_mark("something-new").2, None);
}

#[test]
fn sidebar_group_buckets_by_local_day() {
    let today = 1000;
    assert_eq!(sidebar_group(1000, today), SidebarGroup::Today);
    assert_eq!(sidebar_group(1200, today), SidebarGroup::Today);
    assert_eq!(sidebar_group(999, today), SidebarGroup::Yesterday);
    assert_eq!(sidebar_group(998, today), SidebarGroup::Last7Days);
    assert_eq!(sidebar_group(993, today), SidebarGroup::Last7Days);
    assert_eq!(sidebar_group(992, today), SidebarGroup::Older);
}

// ------------------------------------------------------------------
// Status strip task STEP 4: the short-prefix split of row labels.
// ------------------------------------------------------------------

#[test]
fn split_label_prefix_takes_the_short_prefix_out_of_the_title() {
    // The task's own example: "Window: useful sidebar rows" — the prefix
    // "window" leads the details, the title keeps the rest capitalised.
    assert_eq!(
        split_label_prefix("Window: useful sidebar rows"),
        (Some("window".to_string()), "Useful sidebar rows".to_string())
    );
    // The prefix is lower-cased even when the label capitalises it.
    assert_eq!(
        split_label_prefix("WINDOW: x"),
        (Some("window".to_string()), "X".to_string())
    );
    // Sixteen characters is the cap: exactly 16 splits, 17 does not.
    let sixteen = "a".repeat(16);
    assert_eq!(
        split_label_prefix(&format!("{sixteen}: t")),
        (Some(sixteen.clone()), "T".to_string())
    );
    let seventeen = "a".repeat(17);
    assert_eq!(
        split_label_prefix(&format!("{seventeen}: t")),
        (None, format!("{seventeen}: t"))
    );
    // A prefix with a space is not a prefix.
    assert_eq!(
        split_label_prefix("My Window: t"),
        (None, "My Window: t".to_string())
    );
    // A prefix starting with "/" is a path, not a kind.
    assert_eq!(
        split_label_prefix("/home/jk: t"),
        (None, "/home/jk: t".to_string())
    );
    // No ": " at all: the label stands.
    assert_eq!(
        split_label_prefix("useful sidebar rows"),
        (None, "useful sidebar rows".to_string())
    );
    // An empty rest is no title: the label stands.
    assert_eq!(
        split_label_prefix("Window: "),
        (None, "Window: ".to_string())
    );
    // The first ": " wins: later ones stay in the title.
    assert_eq!(
        split_label_prefix("Window: a: b"),
        (Some("window".to_string()), "A: b".to_string())
    );
}

#[test]
fn local_day_number_uses_the_offset() {
    assert_eq!(local_day_number(0, 0), 0);
    assert_eq!(local_day_number(86_400_000, 0), 1);
    // 23:59:59 UTC is already the next local day one hour east of UTC.
    assert_eq!(local_day_number(86_399_999, 3_600), 1);
    // 00:00:01 UTC is still the previous local day one hour west of UTC.
    assert_eq!(local_day_number(1, -3_600), -1);
}

#[test]
fn local_utc_offset_is_plausible() {
    let offset = local_utc_offset_secs();
    assert!(
        offset.abs() <= 14 * 3600,
        "implausible tz offset: {offset}"
    );
}

/// The 2026-12-22 audit, real case 1: "Repo: ~/dsh-rs, branch main,
/// HEAD x" names ~/dsh-rs — the path ends at the first comma. From a
/// session in ~/dsh-rs the task names its own folder: no warning. (The
/// old code took the whole rest of the line as the path and warned.)
#[test]
fn the_repo_path_ends_at_the_first_comma() {
    assert_eq!(
        repo_warning("Repo: ~/dsh-rs, branch main, HEAD bd69c3c", "~/dsh-rs"),
        None,
        "the right folder warned because the path ran to the line end"
    );
    // The same text from another folder still warns, naming only the
    // parsed path — not the branch and HEAD suffix.
    let warning = repo_warning(
        "Repo: ~/dsh-rs, branch main, HEAD bd69c3c",
        "/tmp/other-repo",
    )
    .expect("another folder must warn");
    assert!(
        warning.contains("~/dsh-rs"),
        "the warning does not name the repo: {warning}"
    );
    assert!(
        !warning.contains("branch"),
        "the warning is not short: {warning}"
    );
}

/// The 2026-12-22 audit, real case 2: a session in $HOME naming a repo
/// inside $HOME. The session folder is a parent of the named folder,
/// which is not the session's own ground: it warns. (The old check went
/// silent because the named path started with the session folder.)
#[test]
fn a_session_in_home_naming_a_sub_folder_repo_warns() {
    let home = std::env::var("HOME").unwrap_or_default();
    let warning = repo_warning("Repo: ~/dsh-rs, branch main, HEAD bd69c3c", &home)
        .expect("a session in $HOME naming ~/dsh-rs must warn");
    assert!(warning.contains("~/dsh-rs"), "{warning}");
    assert!(warning.contains(home.as_str()), "{warning}");
}

/// The path stops at the first comma, whitespace or line end; a trailing
/// period is the sentence's, not the path's; quotes and backticks may
/// hold spaces.
#[test]
fn the_named_path_stops_at_comma_whitespace_period_and_quote() {
    assert_eq!(named_repo_path("~/dsh-rs, branch main"), Some("~/dsh-rs"));
    assert_eq!(named_repo_path("/tmp/repo (do work)"), Some("/tmp/repo"));
    assert_eq!(named_repo_path("/tmp/repo\nmore"), Some("/tmp/repo"));
    assert_eq!(
        named_repo_path("~/dsh-rs. Do the work."),
        Some("~/dsh-rs")
    );
    assert_eq!(
        named_repo_path("\"/home/jk/my repo\", branch main"),
        Some("/home/jk/my repo")
    );
    assert_eq!(
        named_repo_path("`/home/jk/my repo`"),
        Some("/home/jk/my repo")
    );
    assert_eq!(named_repo_path(" , rest"), Some(""));
}

/// Silence only when the session folder is the named folder or inside
/// it: a repo inside the session folder, and any unrelated folder, warn.
#[test]
fn silence_only_when_the_folder_is_the_named_folder_or_inside_it() {
    // The named folder IS the session folder: silent.
    assert_eq!(
        repo_warning("Repo: /tmp/dsh-layout-test", "/tmp/dsh-layout-test"),
        None
    );
    // The session folder is inside the named folder: silent.
    assert_eq!(repo_warning("Repo: /tmp", "/tmp/dsh-layout-test"), None);
    // The named folder is inside the session folder: warns.
    assert!(repo_warning(
        "Repo: /tmp/dsh-layout-test/sub",
        "/tmp/dsh-layout-test"
    )
    .is_some());
    // Unrelated folders: warn.
    assert!(repo_warning("Repo: /tmp/other", "/tmp/dsh-layout-test").is_some());
}

/// A synthetic tree: the repo root's `target/release/dsh-rs` exists,
/// the app's own `target` carries none. Walking up from the app's
/// directory finds the engine — that is how the menu launch, which has
/// no terminal PATH, finds it (the "desktop icon" task).
#[test]
fn server_found_by_walking_up_from_the_app_directory() {
    let root = std::env::temp_dir().join(format!(
        "dsh-app-resolve-{}-found-{}",
        std::process::id(),
        nanos()
    ));
    let bin = root.join("target/release/dsh-rs");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    std::fs::write(&bin, b"").unwrap();
    let _folder = TempFolder::new(root.clone());
    let start = root.join("app/target/release");
    assert_eq!(find_server_above(&start), Some(bin));
}

/// The debug build is found too: a tree with only the debug binary
/// resolves to it.
#[test]
fn debug_build_is_found_too() {
    let root = std::env::temp_dir().join(format!(
        "dsh-app-resolve-{}-debug-{}",
        std::process::id(),
        nanos()
    ));
    let bin = root.join("target/debug/dsh-rs");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    std::fs::write(&bin, b"").unwrap();
    let _folder = TempFolder::new(root.clone());
    assert_eq!(find_server_above(&root), Some(bin));
}

/// No binary anywhere in the tree: the walk returns None, and the
/// caller falls back to the bare name on PATH.
#[test]
fn no_server_in_the_tree_is_none() {
    let root = std::env::temp_dir().join(format!(
        "dsh-app-resolve-{}-none-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(root.join("app/target/release")).unwrap();
    let _folder = TempFolder::new(root.clone());
    assert_eq!(find_server_above(&root.join("app/target/release")), None);
}

/// `/compact` on its own, after a space, or across a line break compacts
/// on demand; the rest of the text is the instructions to preserve.
/// `/compactar` and a `/compact` inside a sentence stay ordinary
/// messages.
#[test]
fn the_compact_command_is_recognised_only_as_the_whole_or_first_word() {
    assert_eq!(classify_send("/compact"), SendKind::Compact(None));
    assert_eq!(
        classify_send("/compact keep the API details"),
        SendKind::Compact(Some("keep the API details".to_string()))
    );
    assert_eq!(
        classify_send("/compact\nkeep the API"),
        SendKind::Compact(Some("keep the API".to_string()))
    );
    // (send() trims the text before classifying, so the input here is
    // already trimmed.)
    // "/compactar" begins with a known command: an ordinary message.
    assert_eq!(classify_send("/compactar"), SendKind::Message);
    // A "/compact" in the middle of a text is an ordinary message.
    assert_eq!(classify_send("run /compact now"), SendKind::Message);
    assert_eq!(classify_send("see /compact for details"), SendKind::Message);
    // A path is an ordinary message.
    assert_eq!(classify_send("/home/x"), SendKind::Message);
    // A plain message.
    assert_eq!(classify_send("hello"), SendKind::Message);
    // A one-word unknown slash command.
    assert_eq!(classify_send("/xyz"), SendKind::UnknownCommand);
}

/// The unknown-command guard: a single word starting with `/` that is
/// neither a known command nor a path. A path (`/home/x`), a known
/// command (`/compact`, `/compactar`), a plain word and any multi-word
/// text are not unknown commands.
#[test]
fn the_unknown_command_guard() {
    assert!(is_unknown_command("/xyz"));
    assert!(is_unknown_command("/"));
    assert!(!is_unknown_command("/home/x"));
    assert!(!is_unknown_command("/compact"));
    assert!(!is_unknown_command("/compactar"));
    assert!(!is_unknown_command("hello"));
    assert!(!is_unknown_command("hello world"));
    assert!(!is_unknown_command("/compact keep this"));
    assert!(!is_unknown_command("a /xyz"));
}

/// The local commands the popup offers: `/new`, `/stop`, `/folder` and `/help`
/// stand alone; `/effort` carries a level (an unrecognised level is still an
/// Effort so the command can report its usage). A command glued to other text
/// is an ordinary message; a single unknown word is an unknown command.
#[test]
fn the_local_commands_are_recognised() {
    assert_eq!(classify_send("/new"), SendKind::New);
    assert_eq!(classify_send("/stop"), SendKind::Stop);
    assert_eq!(classify_send("/folder"), SendKind::Folder);
    assert_eq!(classify_send("/help"), SendKind::Help);
    assert_eq!(classify_send("/effort"), SendKind::Effort(String::new()));
    assert_eq!(
        classify_send("/effort low"),
        SendKind::Effort("low".to_string())
    );
    assert_eq!(
        classify_send("/effort high"),
        SendKind::Effort("high".to_string())
    );
    assert_eq!(
        classify_send("/effort xhigh"),
        SendKind::Effort("xhigh".to_string())
    );
    assert_eq!(
        classify_send("/effort bogus"),
        SendKind::Effort("bogus".to_string())
    );
    // A command glued to other text is an ordinary message.
    assert_eq!(classify_send("/new now"), SendKind::Message);
    assert_eq!(classify_send("/stop it"), SendKind::Message);
    // A single unknown word is an unknown command, as before.
    assert_eq!(classify_send("/newsession"), SendKind::UnknownCommand);
    assert_eq!(classify_send("/effortlow"), SendKind::UnknownCommand);
}

/// The token counts in the compact line carry thousands separators.
#[test]
fn token_counts_get_thousands_separators() {
    assert_eq!(format_count(0), "0");
    assert_eq!(format_count(999), "999");
    assert_eq!(format_count(1000), "1,000");
    assert_eq!(format_count(92300), "92,300");
    assert_eq!(format_count(21400), "21,400");
    assert_eq!(format_count(1234567), "1,234,567");
}

// ------------------------------------------------------------------
// Sidebar task step 3: the pure width functions. The reading column
// resolves against the chat area, the sidebar against the window, and
// a drag advances the width by the pointer travel (twice it, for the
// centred reading column).
// ------------------------------------------------------------------

/// The reading width: the default 760, the preference when the chat area
/// affords it, `chat_width - 176` as the ceiling, the 640 floor even in
/// a chat area too narrow for it.
#[test]
fn reading_width_limits() {
    use super::theme;
    // A roomy chat area shows the default.
    assert_eq!(resolve_reading_width(2000., None), 760.);
    // A preference shows when the chat area affords it.
    assert_eq!(resolve_reading_width(2000., Some(900.)), 900.);
    // The ceiling: chat_width - 176 caps the preference.
    assert_eq!(resolve_reading_width(1000., Some(900.)), 824.);
    // The default fits under that ceiling unchanged.
    assert_eq!(resolve_reading_width(1000., None), 760.);
    // A chat area below 640 + 176 shows the floor, not less.
    assert_eq!(resolve_reading_width(700., None), 640.);
    assert_eq!(resolve_reading_width(700., Some(900.)), 640.);
    assert_eq!(resolve_reading_width(300., Some(900.)), 640.);
    // The exact ceiling edge.
    assert_eq!(
        resolve_reading_width(theme::READING_WIDTH_MIN + theme::READING_EDGE_BUDGET, None),
        theme::READING_WIDTH_MIN
    );
}

/// The sidebar width: 240..=480, limited by the window so the chat area
/// keeps its 688 px floor when the window affords it; a window too
/// narrow for the floor at any width shows the floor.
#[test]
fn sidebar_width_limits() {
    // A wide window shows the default 300.
    assert_eq!(resolve_sidebar_width(1700., None), 300.);
    // The saved preference, clamped to 240..=480.
    assert_eq!(resolve_sidebar_width(1700., Some(500.)), 480.);
    assert_eq!(resolve_sidebar_width(1700., Some(100.)), 240.);
    // Room-limited: 1000 px leaves 312 px of room, so 480 shrinks to 312.
    assert_eq!(resolve_sidebar_width(1000., Some(480.)), 312.);
    // 1400 px affords the full ceiling.
    assert_eq!(resolve_sidebar_width(1400., Some(480.)), 480.);
    // A small window: the chat floor wins, the sidebar keeps its floor.
    assert_eq!(resolve_sidebar_width(900., Some(480.)), 240.);
    assert_eq!(resolve_sidebar_width(600., None), 240.);
    // The exact edge: 688 + 240 = 928 affords the sidebar floor.
    assert_eq!(resolve_sidebar_width(928., Some(480.)), 240.);
    assert_eq!(resolve_sidebar_width(929., Some(480.)), 241.);
}

/// The reading drag: the centred column changes by twice the pointer
/// travel from the press — the left handle grows moving left, the right
/// handle grows moving right — clamped to the limits.
#[test]
fn reading_drag_doubles_the_travel() {
    let left = WidthDrag {
        handle: WidthHandle::ReadingLeft,
        start_width: 760.,
        origin_x: 500.,
        applied_x: 500.,
        max_width: 1284.,
        moved: false,
    };
    // 100 px left grows the column by 200.
    let (width, applied_x) = apply_width_drag(&left, 400., 640.);
    assert_eq!(width, 960.);
    assert_eq!(applied_x, 400.);
    // 100 px right shrinks by 200, floored at the minimum.
    let (width, _) = apply_width_drag(&left, 600., 640.);
    assert_eq!(width, 640.); // 760 - 200 = 560, clamped up to 640.
    // Far enough left caps at the maximum.
    let (width, _) = apply_width_drag(&left, 0., 640.);
    assert_eq!(width, 1284.); // 760 + 1000 = 1760, clamped down.

    let right = WidthDrag {
        handle: WidthHandle::ReadingRight,
        start_width: 760.,
        origin_x: 900.,
        applied_x: 900.,
        max_width: 1284.,
        moved: false,
    };
    // 50 px right grows by 100.
    let (width, _) = apply_width_drag(&right, 950., 640.);
    assert_eq!(width, 860.);
    // 50 px left shrinks by 100.
    let (width, _) = apply_width_drag(&right, 850., 640.);
    assert_eq!(width, 660.);
}

/// The sidebar drag: one to one with the pointer travel, clamped to
/// 240..=the ceiling the window allows.
#[test]
fn sidebar_drag_is_one_to_one() {
    let drag = WidthDrag {
        handle: WidthHandle::Sidebar,
        start_width: 300.,
        origin_x: 300.,
        applied_x: 300.,
        max_width: 480.,
        moved: false,
    };
    let (width, _) = apply_width_drag(&drag, 350., 240.);
    assert_eq!(width, 350.);
    let (width, _) = apply_width_drag(&drag, 1000., 240.);
    assert_eq!(width, 480.);
    let (width, _) = apply_width_drag(&drag, 0., 240.);
    assert_eq!(width, 240.);
}

/// The file panel drag (file panel part 3): one to one with the pointer
/// travel, and it grows when the pointer moves left — its handle is on the
/// panel's left edge.
#[test]
fn file_panel_drag_grows_left() {
    let drag = WidthDrag {
        handle: WidthHandle::FilePanel,
        start_width: 720.,
        origin_x: 880.,
        applied_x: 880.,
        max_width: 912.,
        moved: false,
    };
    // 50 px left grows the panel by 50.
    let (width, _) = apply_width_drag(&drag, 830., 360.);
    assert_eq!(width, 770.);
}

/// The handle limits and defaults.
#[test]
fn width_handle_limits_and_defaults() {
    assert_eq!(WidthHandle::ReadingLeft.min_width(), 640.);
    assert_eq!(WidthHandle::ReadingRight.min_width(), 640.);
    assert_eq!(WidthHandle::Sidebar.min_width(), 240.);
    assert_eq!(WidthHandle::ReadingLeft.default_width(), 760.);
    assert_eq!(WidthHandle::ReadingRight.default_width(), 760.);
    assert_eq!(WidthHandle::Sidebar.default_width(), 300.);
    assert!(WidthHandle::ReadingLeft.doubled_travel());
    assert!(WidthHandle::ReadingRight.doubled_travel());
    assert!(!WidthHandle::Sidebar.doubled_travel());
}

// ------------------------------------------------------------------
// Model control recovery (Juan 2026-12-25): the two pure functions
// behind the control's guard and the clearing of an out-of-date
// failure. They never run the scripts — the tests build the states
// directly.
// ------------------------------------------------------------------

/// Whether an action is under way (fault A): `Starting` and `Stopping`
/// are; `None` and `Failed` are not — a new action replaces the old
/// failure. Under the old rule — `model_action.is_some()` — a failed
/// start or stop blocked every click until the app restarted.
#[test]
fn action_under_way_holds_only_starting_and_stopping() {
    assert!(action_under_way(&Some(ModelAction::Starting(
        Engine::Rust,
        Instant::now(),
    ))));
    assert!(action_under_way(&Some(ModelAction::Stopping)));
    assert!(!action_under_way(&None));
    // A failed start or stop never blocks the next click.
    assert!(!action_under_way(&Some(ModelAction::Failed {
        kind: FailedKind::Start,
        error: "port 8094 is already in use".into(),
        state: ModelState::Off,
    })));
    assert!(!action_under_way(&Some(ModelAction::Failed {
        kind: FailedKind::Stop,
        error: "chao did not finish within 2 minutes".into(),
        state: ModelState::Up {
            model: "qwen4-35b-a3b-nvfp4".into(),
            engine: "Rust engine".into(),
        },
    })));
}

/// Whether a failure is out of date: only a `Failed` can be, and only
/// when the fresh [`ModelState`] differs from the one it keeps — a
/// different state means the model moved on since it failed.
#[test]
fn failed_is_out_of_date_only_when_the_state_moved() {
    let off = ModelState::Off;
    let up = ModelState::Up {
        model: "qwen4-35b-a3b-nvfp4".into(),
        engine: "Rust engine".into(),
    };
    let failed = |state: ModelState| {
        Some(ModelAction::Failed {
            kind: FailedKind::Start,
            error: "boom".into(),
            state,
        })
    };
    // No failure: never out of date.
    assert!(!failed_is_out_of_date(&None, &up));
    assert!(!failed_is_out_of_date(
        &Some(ModelAction::Starting(Engine::Rust, Instant::now())),
        &up
    ));
    assert!(!failed_is_out_of_date(&Some(ModelAction::Stopping), &off));
    // A failure whose kept state still stands is not out of date.
    assert!(!failed_is_out_of_date(&failed(off.clone()), &off));
    assert!(!failed_is_out_of_date(&failed(up.clone()), &up));
    // A different fresh state makes it out of date.
    assert!(failed_is_out_of_date(&failed(off.clone()), &up));
    assert!(failed_is_out_of_date(&failed(up.clone()), &off));
    assert!(failed_is_out_of_date(&failed(ModelState::NotAnswering), &up));
    // Up under another model or engine is still a different state.
    assert!(failed_is_out_of_date(
        &failed(up.clone()),
        &ModelState::Up {
            model: "llama-3-8b".into(),
            engine: "Basalt".into(),
        }
    ));
}

// ------------------------------------------------------------------
// Two agents screen flow (Juan 2026-12-29): finding dsh-pair, the phase
// decision from the texts, the run.log tail, the comm check and one
// spawn test with the fake script and a temp home. No test touches a
// real engine, ~/dsh-pair-home, chao or any manifiestate_* command.
// ------------------------------------------------------------------

/// A synthetic tree: the repo root's `target/release/dsh-pair` exists,
/// the app's own `target` carries none. Walking up from the app's
/// directory finds dsh-pair — the way the app finds the program, like
/// [`find_server_above`] finds the engine above.
#[test]
fn pair_found_by_walking_up_from_the_app_directory() {
    let root = std::env::temp_dir().join(format!(
        "dsh-app-resolve-{}-pair-{}",
        std::process::id(),
        nanos()
    ));
    let bin = root.join("target/release/dsh-pair");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    std::fs::write(&bin, b"").unwrap();
    let _folder = TempFolder::new(root.clone());
    let start = root.join("app/target/release");
    assert_eq!(find_pair_above(&start), Some(bin));
}

/// No dsh-pair anywhere in the tree: the walk returns None, and the
/// caller falls back to the bare name on PATH.
#[test]
fn no_pair_in_the_tree_is_none() {
    let root = std::env::temp_dir().join(format!(
        "dsh-app-resolve-{}-pair-none-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(root.join("app/target/release")).unwrap();
    let _folder = TempFolder::new(root.clone());
    assert_eq!(find_pair_above(&root.join("app/target/release")), None);
}

/// The phase decision from the texts, in the order of precedence: the run
/// of run.json alive with no result; then planning.json when it is newer
/// than run.json or there is no run.json ("planning", "failed", "ready");
/// then the run.json with its result — Run — or without it — Died; then
/// events.jsonl alone: Run; then nothing: the idle box. A bad text never
/// fails the screen.
#[test]
fn the_phase_follows_the_order_of_precedence() {
    use pair_run::{Phase, PlanRow};
    // Nothing of the above: the idle box.
    assert_eq!(pair_run::phase(None, None, None, None, None, None, |_| true), Phase::Idle);
    // events.jsonl alone: the run screen.
    assert_eq!(pair_run::phase(None, Some(""), None, None, None, None, |_| false), Phase::Run);
    // Run data wins over planning.json.
    let planning = r#"{"state":"planning","started_at_ms":1000,"pid":7,"goal":"ship","error":null}"#;
    let run = r#"{"started_at_ms":0,"pid":424242,"plan":{"goal":"ship","tasks":[{"title":"one"}]}}"#;
    assert_eq!(
        pair_run::phase(Some(run), Some(""), Some(planning), None, None, None, |_| true),
        Phase::Run
    );
    // The pid of run.json alive and no result.json: the run screen.
    assert_eq!(pair_run::phase(Some(run), None, None, None, None, None, |_| true), Phase::Run);
    // result.json stands between: the run screen, not Died.
    assert_eq!(pair_run::phase(Some(run), None, None, None, Some("{}"), None, |_| false), Phase::Run);
    // The special case: run.json exists, result.json is missing and the
    // pid is gone — the last 10 lines of run.log instead of the lanes.
    let log = (1..=12).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    assert_eq!(
        pair_run::phase(Some(run), None, None, None, None, Some(&log), |_| false),
        Phase::Died {
            log: (3..=12).map(|n| format!("line {n}")).collect()
        }
    );
    // planning.json "planning" with the planner's pid alive: the word and
    // the minutes since the start. With the pid gone it is Failed —
    // `a_planner_whose_pid_is_gone_is_failed` below checks that.
    assert_eq!(
        pair_run::phase(None, None, Some(planning), None, None, None, |_| true),
        Phase::Planning { started_at_ms: 1000 }
    );
    // "failed": the error text, with the goal still in the goal box —
    // the task's own example.
    let failed = r#"{"state":"failed","started_at_ms":1000,"pid":7,"goal":"ship","error":"no engine for A at http://127.0.0.1:8094/v1"}"#;
    assert_eq!(
        pair_run::phase(None, None, Some(failed), None, None, None, |_| false),
        Phase::Failed {
            error: "no engine for A at http://127.0.0.1:8094/v1".into(),
            goal: "ship".into()
        }
    );
    // "ready": the tasks of plan.json in order — id, title, files, needs
    // and proves.
    let ready = r#"{"state":"ready","started_at_ms":2000,"pid":7,"goal":"ship","error":null}"#;
    let plan = r#"{"goal":"ship","tasks":[{"title":"one","request":"r","files":["a.txt"],"needs":[],"minutes":1,"review":false,"gives":"a.txt","proves":null},{"title":"two","request":"r","files":["b.txt"],"needs":[0],"minutes":1,"review":true,"gives":"b.txt","proves":0}]}"#;
    assert_eq!(
        pair_run::phase(None, None, Some(ready), Some(plan), None, None, |_| false),
        Phase::Ready {
            rows: vec![
                PlanRow {
                    id: 0,
                    title: "one".into(),
                    files: vec!["a.txt".into()],
                    needs: vec![],
                    proves: None
                },
                PlanRow {
                    id: 1,
                    title: "two".into(),
                    files: vec!["b.txt".into()],
                    needs: vec![0],
                    proves: Some(0)
                },
            ]
        }
    );
    // A bad planning.json is no planning text: the idle box.
    assert_eq!(pair_run::phase(None, None, Some("{"), None, None, None, |_| false), Phase::Idle);
}

/// The run.log tail: the last lines in order; fewer lines than the cap
/// gives them all. A missing file is none — the caller passes no text.
#[test]
fn the_run_log_tail_takes_the_last_lines() {
    let text = "a\nb\nc\nd\ne\n";
    assert_eq!(
        pair_run::log_tail(text, 3),
        vec!["c".to_string(), "d".to_string(), "e".to_string()]
    );
    assert_eq!(
        pair_run::log_tail(text, 10),
        vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
            "e".to_string()
        ]
    );
    assert_eq!(pair_run::log_tail("", 10), Vec::<String>::new());
}

/// The comm check: true for a copy of /bin/sleep named dsh-pair in a
/// temp folder — /proc/PID/comm is the name the process was exec'd
/// under — and false for the test's own pid.
#[test]
fn the_comm_check_takes_dsh_pair_and_refuses_the_rest() {
    // The test's own pid: not dsh-pair.
    assert!(!pair_launch::pid_is_pair(std::process::id()));
    let sleep = std::path::Path::new("/bin/sleep");
    if !sleep.is_file() {
        return;
    }
    let root = std::env::temp_dir().join(format!(
        "dsh-app-pair-comm-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let fake = root.join("dsh-pair");
    std::fs::copy(sleep, &fake).unwrap();
    let _folder = TempFolder::new(root.clone());
    // The copy: coreutils refuses the unknown name and exits at once, so
    // the child stands as a zombie until waited — and /proc keeps the
    // comm of a zombie readable. Either way the check reads "dsh-pair".
    let mut child = std::process::Command::new(&fake).arg("5").spawn().unwrap();
    assert!(pair_launch::pid_is_pair(child.id()));
    let _ = child.wait();
}

/// One spawn test with the fake script and a temp home: Start writes
/// run.log and run.json, and Stop with the comm check kills the process
/// group. The fake script is copied under the name dsh-pair — a script
/// carries the name it was exec'd under as its comm — so the comm check
/// of Stop takes it. Never a real engine, never ~/dsh-pair-home.
#[test]
fn start_writes_the_run_files_and_stop_kills_the_group() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = manifest.join("tests/fake_pair.sh");
    assert!(
        script.is_file(),
        "the fake script is missing at {}",
        script.display()
    );
    let root = std::env::temp_dir().join(format!(
        "dsh-app-pair-start-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let bin = root.join("dsh-pair");
    std::fs::copy(&script, &bin).unwrap();
    let home = root.join("dsh-pair-home");
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let _folder = TempFolder::new(root.clone());

    pair_launch::start_run(&bin, &home, &repo).expect("the fake run starts");

    // run.log exists from the Start — truncated at every Start.
    assert!(home.join("run.log").is_file(), "run.log is missing");

    // run.json appears — the test waits for the receipt, not for time.
    let run_json = home.join("run.json");
    let mut tries = 0;
    let pid = loop {
        if let Ok(text) = std::fs::read_to_string(&run_json) {
            if let Some(info) = pair_run::parse_run_json(&text) {
                break info.pid;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        tries += 1;
        assert!(tries < 200, "run.json never appeared in {}", home.display());
    };

    // Stop with the comm check kills the process group.
    assert!(
        pair_launch::stop(&home).expect("stop reads the home"),
        "the group kill succeeded"
    );

    // The pid is gone — not a zombie that looks alive: the reaper thread
    // of the spawn took it.
    let mut tries = 0;
    while std::path::Path::new(&format!("/proc/{pid}")).exists() {
        std::thread::sleep(std::time::Duration::from_millis(50));
        tries += 1;
        assert!(tries < 200, "the pid {pid} never went away");
    }

    // A comm that is not dsh-pair sends nothing: the test's own pid.
    let home2 = root.join("home2");
    std::fs::create_dir_all(&home2).unwrap();
    std::fs::write(
        home2.join("run.json"),
        format!(
            r#"{{"started_at_ms":0,"pid":{},"plan":{{"goal":"g","tasks":[]}}}}"#,
            std::process::id()
        ),
    )
    .unwrap();
    assert!(
        !pair_launch::stop(&home2).expect("stop reads the home"),
        "a comm that is not dsh-pair sends nothing"
    );
    // The test process stands — nothing was sent to it.
}

/// The child that dies at once with the Start button: the fake copied
/// under the name die-pair prints one line of error and exits 1 without
/// writing. `start_run` returns Ok, the receipt fires true, run.log holds
/// the error and run.json does not exist. The test waits for the receipt,
/// never for time. Never a real engine, never ~/dsh-pair-home.
#[test]
fn start_with_the_die_fake_fires_true_and_keeps_the_run_log() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = manifest.join("tests/fake_pair.sh");
    assert!(
        script.is_file(),
        "the fake script is missing at {}",
        script.display()
    );
    let root = std::env::temp_dir().join(format!(
        "dsh-app-pair-die-start-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let bin = root.join("die-pair");
    std::fs::copy(&script, &bin).unwrap();
    let home = root.join("dsh-pair-home");
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let _folder = TempFolder::new(root.clone());

    let rx = pair_launch::start_run(&bin, &home, &repo).expect("the die fake starts");
    // The receipt fires when the child exits: a generous guard keeps a
    // broken child from hanging the test.
    let died = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the receipt fires");
    assert!(died, "the child died without writing run.json");
    let log =
        std::fs::read_to_string(home.join("run.log")).expect("run.log exists from the Start");
    assert!(log.contains("boom"), "run.log holds the error: {log}");
    assert!(!home.join("run.json").exists(), "run.json does not exist");
}

/// The child that dies at once with the Plan button: the same fake under
/// the name die-pair — the receipt fires true and planning.json does not
/// exist. The test waits for the receipt, never for time. Never a real
/// engine, never ~/dsh-pair-home.
#[test]
fn plan_with_the_die_fake_fires_true_and_writes_no_planning_json() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = manifest.join("tests/fake_pair.sh");
    assert!(
        script.is_file(),
        "the fake script is missing at {}",
        script.display()
    );
    let root = std::env::temp_dir().join(format!(
        "dsh-app-pair-die-plan-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let bin = root.join("die-pair");
    std::fs::copy(&script, &bin).unwrap();
    let home = root.join("dsh-pair-home");
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let _folder = TempFolder::new(root.clone());

    let rx = pair_launch::start_plan(&bin, &home, &repo, "ship").expect("the die fake starts");
    let died = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the receipt fires");
    assert!(died, "the child died without writing planning.json");
    assert!(
        !home.join("planning.json").exists(),
        "planning.json does not exist"
    );
}

/// A plan that fails twice the same way: the planner fails and writes
/// "failed" to planning.json — the receipt is Some(false), the child wrote
/// its file — and the phase stays Failed, so the read loop's phase-change
/// branch never fires and Plan would stay off. Two failed planning.json
/// texts with the same started_at_ms give equal pair_run::phase results
/// (Phase::Failed with the same error and goal), and after each child's
/// receipt the pure decision turns Plan back on: pair_action_pending
/// false, and the amber "the planner ended" line only for the receipt
/// Some(true). No real child needed: the decision carries the assertion.
/// Never a real engine, never ~/dsh-pair-home.
#[test]
fn a_plan_that_fails_twice_the_same_way_keeps_plan_on_after_each_receipt() {
    let root = std::env::temp_dir().join(format!(
        "dsh-app-pair-plan-twice-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let home = root.join("dsh-pair-home");
    std::fs::create_dir_all(&home).unwrap();
    let _folder = TempFolder::new(root.clone());
    let write = |text: &str| std::fs::write(home.join("planning.json"), text).unwrap();

    // The same goal failing twice the same way: two failed planning.json
    // texts with the same started_at_ms, the planner's pid apart.
    let first = r#"{"state":"failed","started_at_ms":1000,"pid":7,"goal":"ship","error":"no engine for A at http://127.0.0.1:8094/v1"}"#;
    let second = r#"{"state":"failed","started_at_ms":1000,"pid":8,"goal":"ship","error":"no engine for A at http://127.0.0.1:8094/v1"}"#;

    // Each text gives the same phase — Failed with the same error and goal
    // — so the phase-change branch of the read loop never fires between
    // the two failures.
    write(first);
    let phase = pair_launch::read_phase(&home);
    write(second);
    assert_eq!(pair_launch::read_phase(&home), phase);
    assert_eq!(
        phase,
        pair_run::Phase::Failed {
            error: "no engine for A at http://127.0.0.1:8094/v1".into(),
            goal: "ship".into()
        }
    );

    // After each child's receipt the Plan button is on again: a click had
    // set pair_action_pending true; the receipt — Some(false), the planner
    // wrote planning.json — clears it and shows no amber line.
    for receipt in [Some(false), Some(false)] {
        let mut pair_action_pending = true;
        let mut pair_planner_ended = false;
        let (button_on, ended_line) = pair_receipt_flags(receipt);
        if button_on {
            pair_action_pending = false;
        }
        if ended_line {
            pair_planner_ended = true;
        }
        assert!(!pair_action_pending, "the Plan button is on again");
        assert!(!pair_planner_ended, "the amber line is only for Some(true)");
    }

    // The amber line only for the receipt Some(true) — the child ended
    // without writing its file — and pending clears there too.
    let (button_on, ended_line) = pair_receipt_flags(Some(true));
    assert!(button_on, "Some(true) also turns the button on");
    assert!(ended_line, "the amber line shows for Some(true)");
}

/// The whole path of a second run in a temp home, with files and the app's
/// own functions only — never a real engine, never ~/dsh-pair-home: idle,
/// planning, ready, running, finished, New goal (nothing deleted),
/// planning again, ready again with the old run files still there, running
/// again. The phase is checked at every step.
#[test]
fn the_second_run_walks_the_whole_path_in_a_temp_home() {
    let root = std::env::temp_dir().join(format!(
        "dsh-app-pair-walk-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let home = root.join("dsh-pair-home");
    std::fs::create_dir_all(&home).unwrap();
    let _folder = TempFolder::new(root.clone());
    let me = std::process::id();
    // A base "now" in ms and offsets: the clock may tie between calls, and
    // the phase compares started_at_ms with >.
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let t = |off: u64| base + off;
    let write = |name: &str, text: &str| std::fs::write(home.join(name), text).unwrap();
    let ready_rows = || {
        vec![
            pair_run::PlanRow {
                id: 0,
                title: "one".into(),
                files: vec![],
                needs: vec![],
                proves: None,
            },
            pair_run::PlanRow {
                id: 1,
                title: "two".into(),
                files: vec![],
                needs: vec![],
                proves: None,
            },
        ]
    };

    // Idle: nothing in the home.
    assert_eq!(pair_launch::read_phase(&home), pair_run::Phase::Idle);

    // Planning: planning.json says "planning" with the live pid.
    write(
        "planning.json",
        &format!(
            r#"{{"state":"planning","started_at_ms":{},"pid":{},"goal":"ship","error":null}}"#,
            t(1_000),
            me
        ),
    );
    assert_eq!(
        pair_launch::read_phase(&home),
        pair_run::Phase::Planning { started_at_ms: t(1_000) }
    );

    // Ready: plan.json and planning.json "ready", same started_at_ms.
    write(
        "plan.json",
        r#"{"goal":"ship","tasks":[{"title":"one"},{"title":"two"}]}"#,
    );
    write(
        "planning.json",
        &format!(
            r#"{{"state":"ready","started_at_ms":{},"pid":{},"goal":"ship","error":null}}"#,
            t(1_000),
            me
        ),
    );
    assert_eq!(
        pair_launch::read_phase(&home),
        pair_run::Phase::Ready { rows: ready_rows() }
    );

    // Running: run.json newer, the pid alive, no result.json.
    write(
        "run.json",
        &format!(
            r#"{{"started_at_ms":{},"pid":{},"plan":{{"goal":"ship","tasks":[{{"title":"one"}},{{"title":"two"}}]}}}}"#,
            t(2_000),
            me
        ),
    );
    write(
        "events.jsonl",
        r#"{"minute":0.0,"agent":"A","step":"write","started":true,"id":0,"title":"one"}"#,
    );
    assert_eq!(pair_launch::read_phase(&home), pair_run::Phase::Run);

    // Finished: result.json appears — the finished screen of today.
    write(
        "result.json",
        r#"{"minutes":3.0,"joined":[0,1],"joins":1,"reviews":2,"fixes":0,"stopped":null}"#,
    );
    assert_eq!(pair_launch::read_phase(&home), pair_run::Phase::Run);

    // New goal: nothing is deleted — the run files stay, and the phase is
    // still the run's.
    assert!(home.join("run.json").is_file());
    assert!(home.join("events.jsonl").is_file());
    assert!(home.join("result.json").is_file());
    assert_eq!(pair_launch::read_phase(&home), pair_run::Phase::Run);

    // Planning again: planning.json newer than run.json.
    write(
        "planning.json",
        &format!(
            r#"{{"state":"planning","started_at_ms":{},"pid":{},"goal":"ship again","error":null}}"#,
            t(3_000),
            me
        ),
    );
    assert_eq!(
        pair_launch::read_phase(&home),
        pair_run::Phase::Planning { started_at_ms: t(3_000) }
    );

    // Ready again with the old run files still there.
    write(
        "planning.json",
        &format!(
            r#"{{"state":"ready","started_at_ms":{},"pid":{},"goal":"ship again","error":null}}"#,
            t(3_000),
            me
        ),
    );
    assert!(home.join("run.json").is_file());
    assert_eq!(
        pair_launch::read_phase(&home),
        pair_run::Phase::Ready { rows: ready_rows() }
    );

    // Running again: run.json newer, result.json goes away and events
    // start empty, as dsh-pair run does.
    std::fs::remove_file(home.join("result.json")).unwrap();
    write("events.jsonl", "");
    write(
        "run.json",
        &format!(
            r#"{{"started_at_ms":{},"pid":{},"plan":{{"goal":"ship again","tasks":[{{"title":"one"}},{{"title":"two"}}]}}}}"#,
            t(4_000),
            me
        ),
    );
    assert_eq!(pair_launch::read_phase(&home), pair_run::Phase::Run);
}

/// "planning" with the planner's pid gone: Failed with the error "the
/// planner stopped". With the pid alive: the Planning phase.
#[test]
fn a_planner_whose_pid_is_gone_is_failed() {
    let planning = r#"{"state":"planning","started_at_ms":1000,"pid":424242,"goal":"ship","error":null}"#;
    assert_eq!(
        pair_run::phase(None, None, Some(planning), None, None, None, |_| false),
        pair_run::Phase::Failed {
            error: "the planner stopped".into(),
            goal: "ship".into()
        }
    );
    assert_eq!(
        pair_run::phase(None, None, Some(planning), None, None, None, |_| true),
        pair_run::Phase::Planning { started_at_ms: 1000 }
    );
}

/// A died run: run.json with the pid gone and no result.json — Died with
/// the last lines of run.log. With result.json: Run, the finished screen.
#[test]
fn a_died_run_shows_its_log_tail() {
    let run = r#"{"started_at_ms":0,"pid":424242,"plan":{"goal":"ship","tasks":[]}}"#;
    let log = "a\nb\nc";
    assert_eq!(
        pair_run::phase(Some(run), None, None, None, None, Some(log), |_| false),
        pair_run::Phase::Died {
            log: vec!["a".to_string(), "b".to_string(), "c".to_string()]
        }
    );
    assert_eq!(
        pair_run::phase(Some(run), None, None, None, Some("{}"), None, |_| false),
        pair_run::Phase::Run
    );
}

/// Stop with Ok(false): the comm check refuses a pid that is not dsh-pair,
/// and the card says "could not stop the run". The mapping covers the
/// three answers of pair_launch::stop.
#[test]
fn stop_with_ok_false_says_could_not_stop_the_run() {
    let root = std::env::temp_dir().join(format!(
        "dsh-app-pair-stop-{}-{}",
        std::process::id(),
        nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let home = root.join("dsh-pair-home");
    std::fs::create_dir_all(&home).unwrap();
    let _folder = TempFolder::new(root.clone());
    // The test's own pid: its comm is not dsh-pair, so the stop sends
    // nothing and answers Ok(false).
    std::fs::write(
        home.join("run.json"),
        format!(
            r#"{{"started_at_ms":0,"pid":{},"plan":{{"goal":"g","tasks":[]}}}}"#,
            std::process::id()
        ),
    )
    .unwrap();
    assert!(
        !pair_launch::stop(&home).expect("stop reads the home"),
        "a comm that is not dsh-pair sends nothing"
    );
    // The card's message for the three answers.
    assert_eq!(
        stop_message(Ok(false)).as_deref(),
        Some("could not stop the run")
    );
    assert_eq!(stop_message(Ok(true)).as_deref(), None);
    assert_eq!(stop_message(Err("boom".into())).as_deref(), Some("boom"));
    // The test process stands — nothing was sent to it.
}
