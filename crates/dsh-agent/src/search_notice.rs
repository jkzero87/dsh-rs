//! The slow-search notice: when a `bash` call ran recursive searches
//! (`grep -r`, `rg`, `find`) joined only by quick programs — the pipes and
//! separators between them — and the call took 10 s or more, one last line
//! of the result tells the model the searches were expensive, so it names
//! the folder it needs next time or reaches for the `grep` tool, which
//! skips ignored folders (the agent never learns a search was expensive on
//! its own). When the search walked a folder that holds `target` or
//! `node_modules` directly or one level down and the command did not
//! exclude it, the line names that folder and gives the exact way out.
//!
//! The command text is read with the notebook's command reader
//! ([`crate::notebook::split_command`]), the same reader the simple-bash-read
//! notice uses — no second parser; the reader gives the parts after a pipe
//! too. Anything the reader cannot split, a search that hands off to
//! another program (`xargs`, `-exec`), a loop, or any part that is neither
//! a recursive search nor a quick program suppresses the line: when in
//! doubt, no line. The caller rides the line on a zero exit or exit 1
//! (grep's "found nothing"); any other failure never carries it.

use std::time::Duration;

use crate::notebook::{Segment, split_command};

/// The floor a recursive search must reach before the notice rides the
/// result: 10 s.
const SLOW_SEARCH: Duration = Duration::from_secs(10);

/// The programs that never make a search slow on their own: the notice
/// accepts them between the searches and after a pipe. `grep` joins them
/// without its recursive flag; `cat` and `sed` join them only when they
/// read a file named in the command, or read the pipe.
const QUICK: [&str; 13] = [
    "cd", "echo", "printf", "true", "pwd", "ls", "head", "tail", "wc", "sort", "uniq", "cut", "tr",
];

/// The notice's text for one search that took `took`.
fn notice_line(took: Duration) -> String {
    format!(
        "[This search took {} s. Name the folder you need, or use the grep tool, which skips ignored folders.]",
        took.as_secs()
    )
}

/// The slow-search line for one command that ran `took`, `None` when the
/// line does not apply: a search faster than [`SLOW_SEARCH`], a command the
/// reader cannot split, a command with no recursive search part, or any
/// part that is neither a recursive search (`grep -r`, `rg`, `find`) nor a
/// quick program.
pub fn slow_search_notice(command: &str, took: Duration) -> Option<String> {
    if took < SLOW_SEARCH {
        return None;
    }
    let segments = split_command(command)?;
    let mut searches = 0;
    for segment in &segments {
        match part(segment) {
            Part::Search => searches += 1,
            Part::Quick => {}
            Part::Other => return None,
        }
    }
    if searches == 0 {
        return None;
    }
    // The base folder of a leading `cd` segment: the search targets that
    // follow are relative to it.
    let base = match segments.first().and_then(|s| s.words.first().map(String::as_str)) {
        Some("cd") => std::path::PathBuf::from(
            segments[0].words.get(1).map(String::as_str).unwrap_or_default(),
        ),
        _ => std::path::PathBuf::new(),
    };
    if let Some(heavy) = heavy_folder(&segments, &base) {
        return Some(heavy_line(took, &heavy.name, &heavy.advice));
    }
    Some(notice_line(took))
}

/// The names of the folders a recursive search walks through that are not
/// worth walking: build output and dependencies.
const HEAVY: [&str; 2] = ["target", "node_modules"];

/// What the notice says about a heavy folder: its name as the command saw
/// it, and the exact way out for the search program that covered it.
struct Heavy {
    name: String,
    advice: String,
}

/// The notice's text when a heavy folder was walked: the time, the folder
/// named, and the exact way out ([`Heavy::advice`]).
fn heavy_line(took: Duration, name: &str, advice: &str) -> String {
    format!(
        "[This search took {} s. It walked into {}. Exclude it with {}.]",
        took.as_secs(),
        name,
        advice
    )
}

/// The heavy folder one of the searches covered and the command did not
/// exclude: the first search whose target holds `target` or `node_modules`
/// directly or one level down. Only folder entry names are read; the heavy
/// folders themselves are never walked into.
fn heavy_folder(segments: &[Segment], base: &std::path::Path) -> Option<Heavy> {
    for segment in segments {
        let program = match segment.words.first().map(String::as_str) {
            Some(p @ ("grep" | "rg" | "find")) => p,
            _ => continue,
        };
        for target in targets_of(program, &segment.words[1..]) {
            let path = base.join(target.trim_end_matches('/'));
            if let Some(name) = heavy_in(&path) {
                if excludes(program, segment, &name) {
                    continue;
                }
                let advice = if program == "find" {
                    "-not -path".to_string()
                } else {
                    format!("--exclude-dir={}", name)
                };
                return Some(Heavy {
                    name: format!("{}/{}", path.display(), name),
                    advice,
                });
            }
        }
    }
    None
}

/// The folders one search segment walks: `find` takes its paths before the
/// first flag; `grep` and `rg` take the pattern first, then the paths.
fn targets_of<'a>(program: &str, args: &'a [String]) -> Vec<&'a str> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if program == "find" {
        let mut out = Vec::new();
        for word in words {
            if word.starts_with('-') {
                break;
            }
            out.push(word);
        }
        return out;
    }
    // grep and rg: skip the flags and the pattern, keep the paths.
    match words.iter().position(|w| !w.starts_with('-')) {
        Some(first) => words[first + 1..]
            .iter()
            .copied()
            .filter(|w| !w.starts_with('-'))
            .collect(),
        None => Vec::new(),
    }
}

/// Whether one search segment excludes the heavy folder `name` itself:
/// `grep` and `rg` with `--exclude-dir=NAME`, `find` with `-not -path`.
fn excludes(program: &str, segment: &Segment, name: &str) -> bool {
    if program == "find" {
        let words: Vec<&str> = segment.words.iter().map(String::as_str).collect();
        return words.iter().any(|w| *w == "-not") && words.iter().any(|w| *w == "-path");
    }
    segment
        .words
        .iter()
        .any(|w| w == &format!("--exclude-dir={}", name))
}

/// The heavy folder name under `path`: the entries of one level, and of the
/// directories one level deeper. Only names are read; a heavy folder found
/// is never walked into.
fn heavy_in(path: &std::path::Path) -> Option<String> {
    let entries: Vec<std::fs::DirEntry> = std::fs::read_dir(path).ok()?.flatten().collect();
    for entry in &entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if HEAVY.contains(&name.as_str()) {
            return Some(name);
        }
    }
    for entry in &entries {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let child = entry.path();
        let child_name = child.file_name().map(|n| n.to_string_lossy().into_owned());
        if child_name.as_deref().is_some_and(|n| HEAVY.contains(&n)) {
            continue;
        }
        for grand in std::fs::read_dir(&child).ok()?.flatten() {
            let name = grand.file_name().to_string_lossy().into_owned();
            if HEAVY.contains(&name.as_str()) {
                return Some(name);
            }
        }
    }
    None
}

/// What one part of the command is: a recursive search, a quick program,
/// or neither.
enum Part {
    Search,
    Quick,
    Other,
}

fn part(segment: &Segment) -> Part {
    match segment.words.first().map(String::as_str) {
        // `rg` is recursive by default; `find` always walks. Neither hands
        // off to another program: `-exec` and friends suppress the line.
        Some("rg") | Some("find")
            if !segment.words[1..]
                .iter()
                .any(|arg| arg.starts_with("-exec") || arg.starts_with("-ok")) =>
        {
            Part::Search
        }
        // `grep` walks with `-r`/`-R`/`--recursive`; without one, it only
        // filters what a file or the pipe gives it.
        Some("grep") if segment.words[1..].iter().any(|arg| recursive_flag(arg)) => Part::Search,
        Some("grep") => Part::Quick,
        // `cat` and `sed` read: quick when they read a file named in the
        // command, or when the pipe feeds them.
        Some("cat") | Some("sed") if segment.piped || segment.words.len() > 1 => Part::Quick,
        Some(name) if QUICK.contains(&name) => Part::Quick,
        _ => Part::Other,
    }
}

/// Whether one grep argument is a recursive flag: `--recursive` or a short
/// cluster carrying `r` or `R` (`-r`, `-R`, `-rn`, ...).
fn recursive_flag(arg: &str) -> bool {
    if arg == "--recursive" {
        return true;
    }
    arg.strip_prefix('-')
        .filter(|flags| !flags.is_empty() && !flags.starts_with('-'))
        .is_some_and(|flags| flags.contains('r') || flags.contains('R'))
}

/// Appends the notice as the last line of a rendered result: the rendered
/// text, the exit code and the output cap stay as they are; the line rides
/// after them, and the cap never cuts it.
pub fn append_notice(text: &mut String, line: &str) {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(line);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up duration: the tests never wait.
    fn slow() -> Duration {
        Duration::from_secs(12)
    }

    #[test]
    fn the_real_web_search_gets_the_line() {
        assert!(slow_search_notice(
            "cd /home/jkzero/dsh-rs && grep -rln \"web.txt\" crates app tools 2>/dev/null; echo ---; cat crates/dsh-agent/src/assets/web.txt",
            slow()
        )
        .is_some());
    }

    #[test]
    fn the_real_piped_search_gets_the_line() {
        assert!(slow_search_notice(
            "grep -rn \"fn gap_2\\|fn gap(\" ~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ 2>/dev/null | head -5",
            slow()
        )
        .is_some());
    }

    #[test]
    fn the_real_mixed_search_gets_the_line() {
        assert!(slow_search_notice(
            "cd /home/jkzero/dsh-rs && grep -rn \"BASALT_BIN_DIR\" --include=\"*\" -l . 2>/dev/null | grep -v target | head; echo ---; cat native/e5/e5.cmake; echo ---; grep -n \"BIN_DIR\\|RUNTIME_OUTPUT\" scratch/e5/basalt-011-src/CMakeLists.txt | head",
            slow()
        )
        .is_some());
    }

    #[test]
    fn a_pipe_inside_a_quoted_pattern_is_part_of_the_pattern() {
        assert!(slow_search_notice("grep -rn \"a|b\" crates/ | head", slow()).is_some());
    }

    #[test]
    fn a_search_piped_into_an_unknown_program_gets_no_line() {
        assert!(slow_search_notice("rg todo | less", slow()).is_none());
        assert!(slow_search_notice("grep -rn x dir/ | python3 s.py", slow()).is_none());
    }

    #[test]
    fn a_search_with_a_glob_gets_the_line() {
        assert!(slow_search_notice("grep -rn X app/src/*.rs | head", slow()).is_some());
        assert!(slow_search_notice("find src/*/ -type f | head", slow()).is_some());
    }

    #[test]
    fn a_substitution_gets_no_line() {
        assert!(slow_search_notice("grep -rn X $(cat files.txt) | head", slow()).is_none());
    }

    /// A temp folder that stands in for the repo: `crates/` and `app/`
    /// under it, `app/target` when `with_target`.
    fn temp_repo(name: &str, with_target: bool) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "search_notice_test_{}_{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("crates")).unwrap();
        std::fs::create_dir_all(dir.join("app")).unwrap();
        if with_target {
            std::fs::create_dir_all(dir.join("app/target")).unwrap();
        }
        dir
    }

    #[test]
    fn the_search_over_a_folder_holding_target_names_it() {
        let repo = temp_repo("names_target", true);
        let command = format!(
            "cd {} && grep -rn \"fn target_env\" crates/ app/ 2>/dev/null | head",
            repo.display()
        );
        let line = slow_search_notice(&command, slow()).expect("a line");
        assert!(line.contains("target"), "{}", line);
        assert!(line.contains("--exclude-dir=target"), "{}", line);
        std::fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn the_excluded_search_keeps_the_present_text() {
        let repo = temp_repo("excluded", true);
        let command = format!(
            "cd {} && grep -rn \"fn target_env\" --exclude-dir=target crates/ app/ 2>/dev/null | head",
            repo.display()
        );
        let line = slow_search_notice(&command, slow()).expect("a line");
        assert_eq!(
            line,
            "[This search took 12 s. Name the folder you need, or use the grep tool, which skips ignored folders.]"
        );
        std::fs::remove_dir_all(&repo).unwrap();
    }

    #[test]
    fn the_folder_without_target_keeps_the_present_text() {
        let repo = temp_repo("no_target", false);
        let command = format!(
            "cd {} && grep -rn \"fn target_env\" crates/ app/ 2>/dev/null | head",
            repo.display()
        );
        let line = slow_search_notice(&command, slow()).expect("a line");
        assert_eq!(
            line,
            "[This search took 12 s. Name the folder you need, or use the grep tool, which skips ignored folders.]"
        );
        std::fs::remove_dir_all(&repo).unwrap();
    }
}