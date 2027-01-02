// No `use super::*`: globbing the crate root trips a rustc 1.100.0
// recursion limit while expanding `#[test]` (the bin target is fine);
// explicit imports keep the test target building.
use std::time::Instant;

use super::{action_under_way, agents_number, failed_is_out_of_date, format_count, FailedKind,
           ModelAction, WidthDrag, WidthHandle};
use crate::cli::find_server_above;
use crate::model_control::Engine;
use crate::title_status::ModelState;
use crate::clock::{
    civil_from_days, clock_label, elapsed_label, idle_worked_label, local_day_number,
    local_utc_offset_secs, worked_label,
};
use crate::commands::{classify_send, is_unknown_command,
                      named_repo_path, repo_warning, SendKind};
use crate::sidebar::{clamp_title, end_mark, folder_display, sidebar_group, split_label_prefix,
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
fn the_sidebar_title_clamps_to_two_lines_at_a_word_with_an_ellipsis() {
    // A fake font for the walk: every character 10 px, a space 5 px, the
    // ellipsis 10 px; the title column is 40 px — four characters a line.
    fn measure(ch: char) -> f32 {
        if ch == ' ' {
            5.
        } else {
            10.
        }
    }
    let line = 40.;
    // The title that fits the two lines stays as it is: "ab" on the first
    // line ("cd" would overflow), "cd" on the second.
    assert_eq!(clamp_title("ab cd", line, measure), "ab cd");
    // A title on the edge of the column: one line, unchanged.
    assert_eq!(clamp_title("abcd", line, measure), "abcd");
    // The cut: line 1 takes "ab", line 2 the whole words that fit with
    // the ellipsis — "cd" — so the title ends with "…" after a whole word.
    assert_eq!(clamp_title("ab cd ef gh", line, measure), "ab cd…");
    // Line 2 takes more than one word when they fit with the ellipsis:
    // line 1 is "ab x" ("y" would overflow), line 2 takes "y z" — the
    // next word ("pq") no longer fits with the ellipsis.
    assert_eq!(clamp_title("ab x y z pq", line, measure), "ab x y z…");
    // The segment "cdef " is 45 px, wider than the 40 px line, so the
    // count breaks it between characters. The cut does the same: line 1
    // ends at the boundary before it, and gpui breaking such a segment
    // between characters lets line 2 carry its beginning up to the
    // ellipsis — the budget is 40 − 10 = 30, so "cde" (30 px; "cdf" would
    // be 40) — and the segment does not end there, so the title ends with
    // "…". "ab cde" is an exact beginning of the title; gpui's wrapper
    // draws "ab cde…" as two lines at the 40 px column ("ab " and "cde…",
    // which is exactly the line). The old expectation "ab…" left line 2
    // empty: it came from comparing the real font's wrapper with this
    // fake font's 40 px column.
    assert_eq!(clamp_title("ab cdef gh", line, measure), "ab cde…");
    // A single word longer than the line is broken between characters:
    // line 1 keeps "abcd", line 2 the continuation up to the ellipsis —
    // "efgh" is 40 px and the budget is 30, so line 2 keeps "efg".
    assert_eq!(clamp_title("abcdefgh ij kl", line, measure), "abcdefg…");
    // The reported title (Juan 2026-12-29): the space stays glued to the
    // "/" (no break before it), so the first segment is "Review /" (75 px),
    // wider than the line — the count breaks it between characters: line 1
    // "Revi", line 2 the continuation "ew" (the "/" no longer fits the
    // 30 px budget: "ew " is 25) — the segment does not end there, so the
    // title ends with "…".
    assert_eq!(
        clamp_title(
            "Review /home/jkzero/dsh-rs/crates/dsh-agent/src/main.rs now",
            line,
            measure
        ),
        "Review…"
    );
    // The path opening the title: gpui breaks after "/", so "/" is a
    // segment of its own and line 1 is just "/" (10 px); "home/" (50 px)
    // is wider than the 40 px line, so the count breaks it between
    // characters — and the cut does the same: line 2 carries its beginning
    // up to the ellipsis, the budget 30 keeps "hom" ("home" would be 40),
    // and the segment does not end there, so the title ends with "…".
    // "/hom" is an exact beginning of the title, with no space inserted
    // where the title has none; gpui's wrapper draws "/hom…" as two lines
    // at the 40 px column (its one 50 px segment, broken between
    // characters: "/hom" and "…"). The old expectation "/…" left line 2
    // empty: it came from comparing the real font's wrapper with this
    // fake font's 40 px column.
    assert_eq!(
        clamp_title(
            "/home/jkzero/dsh-rs/crates/dsh-agent/src/main.rs now",
            line,
            measure
        ),
        "/hom…"
    );
}

#[test]
fn the_sidebar_title_clamps_the_reported_title_at_the_sidebar_width() {
    // The reported title (Juan 2026-12-29) at the width of the sidebar: the
    // title column is sidebar_width - SIDEBAR_TITLE_COLUMN_OFFSET wide. The
    // same fake measure as the test above. The exact clamp, from the one
    // walk over gpui's segments: "Create " (65) and "tools/" (60) fit line
    // 1 (125 of 176); "think_measure.py " (165) starts line 2 and the
    // title runs to five lines, so the cut breaks at the walk's own line-1
    // break — after "tools/" — and line 2 takes the whole segment (165 of
    // the 166 px budget) — "(Python " no longer fits. The clamp is an
    // exact beginning of the title up to "think_measure.py", with no space
    // inserted where the title has none (the old expectation inserted one
    // after "tools/"). gpui draws it as two lines: "Create tools/" (125)
    // and "think_measure.py…" (170, a break after "/" keeps "tools/"
    // whole).
    fn measure(ch: char) -> f32 {
        if ch == ' ' {
            5.
        } else {
            10.
        }
    }
    // The title column at the minimum sidebar width: SIDEBAR_WIDTH_MIN (240,
    // theme.rs) less SIDEBAR_TITLE_COLUMN_OFFSET (64, rows.rs) = 176.
    let line = 240. - 64.;
    let title = "Create tools/think_measure.py (Python standard library only, one file): ...";
    assert_eq!(
        clamp_title(title, line, measure),
        "Create tools/think_measure.py…"
    );
}

#[test]
fn the_clamped_title_is_always_an_exact_beginning_of_the_title() {
    // The rule (Juan 2027-01-01): the clamped title, without its "…", is
    // always an exact beginning of the original title — only spaces at the
    // end may be missing, nothing is ever inserted. Over the titles and
    // widths of the GPUI line-wrapper test (sidebar_test.rs) and the fake
    // font of the clamp tests above.
    fn measure(ch: char) -> f32 {
        if ch == ' ' {
            5.
        } else {
            10.
        }
    }
    let titles = [
        "Create tools/think_measure.py (Python standard library only, one file): ...",
        "Review /home/jkzero/dsh-rs/crates/dsh-agent/src/main.rs now",
        "Fix the /home and the .config folders of dsh-pair in the two-agent window",
        "Supercalifragilisticexpialidociousantidisestablishmentarianism",
    ];
    for &title in titles.iter() {
        for &width in [176., 200., 236., 300.].iter() {
            let out = clamp_title(title, width, measure);
            let head = out.strip_suffix('…').unwrap_or(&out);
            assert!(
                title.starts_with(head),
                "the clamp is not a beginning of the title: {title:?} at {width} gave {out:?}"
            );
        }
    }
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
            model_file: None,
            cards: None,
            context: None,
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
        model_file: None,
        cards: None,
        context: None,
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
            model_file: None,
            cards: None,
            context: None,
        }
    ));
}

/// The two-agent switch's number (Juan 2026-12-29): it follows what is
/// mounted — 2 when the model is up and :8095 answers too, 1 when the
/// model is up alone — and with the model off or not answering the last
/// number is kept: an engine started by hand on one card only ever shows
/// 1, and a stopped model keeps the number it had.
#[test]
fn agents_number_follows_what_is_mounted() {
    let up = ModelState::Up {
        model: "qwen4-35b-a3b-nvfp4".into(),
        engine: "Rust engine".into(),
        model_file: None,
        cards: None,
        context: None,
    };
    // Both cards answer: 2, from any last number.
    assert_eq!(agents_number(&up, true, 1), 2);
    assert_eq!(agents_number(&up, true, 2), 2);
    // One card only: 1 — an engine started by hand shows 1.
    assert_eq!(agents_number(&up, false, 2), 1);
    assert_eq!(agents_number(&up, false, 1), 1);
    // The model off or not answering: the last number is kept.
    assert_eq!(agents_number(&ModelState::Off, true, 2), 2);
    assert_eq!(agents_number(&ModelState::Off, false, 1), 1);
    assert_eq!(agents_number(&ModelState::NotAnswering, true, 2), 2);
    assert_eq!(agents_number(&ModelState::NotAnswering, false, 1), 1);
}
