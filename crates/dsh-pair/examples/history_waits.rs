//! history_waits — how many of the behind_other waits of the replay were
//! really needed.
//!
//! It runs the same replay as `history` over the same range (default
//! `6caccf1^..ef0e9d4`, so the same 121 commits) and, for every behind_other
//! wait segment of [`dsh_pair::replay::BehindOtherWait`], takes the waiting
//! task T and the holding tasks O, maps them to their commits with
//! [`history_tasks`], and gives the wait one class, the first that applies.
//! It looks only at the files the replay counts, the files of the tasks.
//!
//! a. same_lines: at T's parent, `git blame` on the lines T removes or
//!    changes, and on the line just before and just after each of its
//!    insertions: at least one of them was last written by a commit of O.
//! b. uses_new: T's added lines contain, as a whole word, a name that a
//!    commit of O defined in its added lines (fn, struct, enum, trait, const,
//!    static, type, mod) and that did not exist in the repository before that
//!    commit.
//! c. independent: neither.
//!
//! It prints the table of the three classes by the state of the wait
//! (Writing and ToJoin), in hours and in waits, the sum of the segment
//! minutes against the behind_other total, and 5 waits of each class with
//! the subjects of both commits and the shared file.
//!
//! Run it with `cargo run --release -p dsh-pair --example history_waits`;
//! add a git range as the first argument to replay another range.

mod history_tasks;

use dsh_pair::replay::{self, Choices, ReplayTask};
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

/// The class of a behind_other wait: the first that applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    SameLines,
    UsesNew,
    Independent,
}

impl Class {
    fn word(self) -> &'static str {
        match self {
            Class::SameLines => "same_lines",
            Class::UsesNew => "uses_new",
            Class::Independent => "independent",
        }
    }
}

/// A classified wait: its class, its segment and the shared files.
struct Wait {
    class: Class,
    seg: replay::BehindOtherWait,
    shared: Vec<String>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let range = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| history_tasks::DEFAULT_RANGE.to_string());
    let repo = Path::new(".");

    // The same tasks as history.rs: the commits of the range in order, so
    // the task id is the place of the commit in this list.
    let commits = history_tasks::commits(&range, repo);
    let tasks: Vec<ReplayTask> = commits
        .iter()
        .map(|c| {
            let write = write_min(c.lines);
            let review = c.lines >= 60;
            ReplayTask {
                title: c.subject.clone(),
                files: c.files.clone(),
                needs: Vec::new(),
                review,
                write_min: write,
                review_min: if review {
                    (0.63 * write).clamp(2.0, 11.0)
                } else {
                    0.0
                },
            }
        })
        .collect();
    let run = replay::run(&tasks, &Choices::quiet(tasks.len()));

    // Classify every behind_other segment.
    let mut waits: Vec<Wait> = Vec::new();
    for seg in &run.behind_other_segments {
        let t_files: Vec<String> = run.board.task(seg.task).files.clone();
        let held: HashSet<String> = seg
            .holders
            .iter()
            .flat_map(|h| run.board.task(*h).files.iter().cloned())
            .collect();
        let shared: Vec<String> = t_files
            .iter()
            .filter(|f| held.contains(*f))
            .cloned()
            .collect();
        let t = &commits[seg.task].hash;
        let o: Vec<(String, Vec<String>)> = seg
            .holders
            .iter()
            .map(|h| (commits[*h].hash.clone(), run.board.task(*h).files.clone()))
            .collect();
        let t_files = tasks[seg.task].files.clone();
        let class = classify(repo, t, &o, &shared, &t_files);
        waits.push(Wait { class, seg: seg.clone(), shared });
    }

    // The sum of the segment minutes against the behind_other total.
    let seg_sum: f64 = run.behind_other_segments.iter().map(|s| s.minutes).sum();
    let total: f64 = run
        .waits
        .iter()
        .map(|w| w.minutes[replay::Cause::BehindOther.index()])
        .sum();
    println!("{} tasks", tasks.len());
    println!(
        "behind_other total: {:.1} h; segments: {:.1} h ({} segments)",
        total / 60.0,
        seg_sum / 60.0,
        run.behind_other_segments.len()
    );
    assert!((seg_sum - total).abs() < 1e-9, "segments {seg_sum}, total {total}");

    // The table: the three classes by the state of the wait, in hours and
    // in waits.
    let states = [
        replay::WaitState::Writing,
        replay::WaitState::ToJoin,
    ];
    println!();
    println!(
        "{:<12} {:>10} {:>8}   {:>10} {:>8}   {:>10} {:>8}",
        "class", "Writing h", "waits", "ToJoin h", "waits", "total h", "waits"
    );
    for class in [Class::SameLines, Class::UsesNew, Class::Independent] {
        let row: Vec<String> = states
            .iter()
            .flat_map(|state| {
                let sel: Vec<&Wait> = waits
                    .iter()
                    .filter(|w| w.class == class && w.seg.state == *state)
                    .collect();
                let hours: f64 = sel.iter().map(|w| w.seg.minutes).sum::<f64>() / 60.0;
                vec![format!("{hours:.1}",), format!("{}", sel.len())]
            })
            .chain({
                let sel: Vec<&Wait> = waits
                    .iter()
                    .filter(|w| w.class == class)
                    .collect();
                let hours: f64 = sel.iter().map(|w| w.seg.minutes).sum::<f64>() / 60.0;
                vec![format!("{hours:.1}"), format!("{}", sel.len())]
            })
            .collect();
        println!("{:<12} {:>10} {:>8}   {:>10} {:>8}   {:>10} {:>8}", class.word(), row[0], row[1], row[2], row[3], row[4], row[5]);
    }
    // Any segment in another state group would not fit the table.
    let other: Vec<&Wait> = waits
        .iter()
        .filter(|w| w.seg.state != replay::WaitState::Writing && w.seg.state != replay::WaitState::ToJoin)
        .collect();
    if !other.is_empty() {
        println!("note: {} segments in another state group", other.len());
    }

    // 5 waits of each class, with both commit subjects and the shared file.
    for class in [Class::SameLines, Class::UsesNew, Class::Independent] {
        println!();
        println!("{} (5 of the {}):", class.word(), waits.iter().filter(|w| w.class == class).count());
        for w in waits.iter().filter(|w| w.class == class).take(5) {
            let t = &commits[w.seg.task];
            let holders: Vec<String> = w
                .seg
                .holders
                .iter()
                .map(|h| format!("{} [{}]", commits[*h].subject, short(&commits[*h].hash)))
                .collect();
            println!(
                "  {:.1} min {:?} T: {} [{}] | O: {} | {}",
                w.seg.minutes,
                w.seg.agent,
                t.subject,
                short(&t.hash),
                holders.join(", "),
                w.shared.join(", ")
            );
        }
    }
}

fn short(hash: &str) -> String {
    hash.chars().take(7).collect()
}

/// The class of one wait: the first that applies. Only the files the replay
/// counts are read, with git commands that only read.
fn classify(
    repo: &Path,
    t: &str,
    o: &[(String, Vec<String>)],
    shared: &[String],
    t_files: &[String],
) -> Class {
    if same_lines(repo, t, o, shared) {
        return Class::SameLines;
    }
    if uses_new(repo, t, o, t_files) {
        return Class::UsesNew;
    }
    Class::Independent
}

/// True when at least one of the lines T removes or changes, or the line
/// just before and just after each of its insertions, was last written at
/// T's parent by a commit of O. The shared files are the only ones that can
/// give a hit: a commit of O never wrote a line of a file it does not touch.
fn same_lines(repo: &Path, t: &str, o: &[(String, Vec<String>)], shared: &[String]) -> bool {
    let o_set: HashSet<&str> = o.iter().map(|(h, _)| h.as_str()).collect();
    for f in shared {
        let Some(diff) = git_out(repo, &["diff", "--no-renames", "--format=", &format!("{t}^"), t, "--", f])
        else {
            continue;
        };
        // The parent lines the wait touches: the lines T removes or changes
        // (the '-' lines), and for each insertion the line just before and
        // just after it (the last old line seen, and the one after it).
        let mut targets: Vec<i64> = Vec::new();
        let mut old: i64 = 0;
        let mut prev_old: Option<i64> = None;
        for line in diff.lines() {
            if let Some(rest) = line.strip_prefix("@@ ") {
                let head = rest.split(" @@").next().unwrap_or(rest);
                let old_part = head.split(' ').find(|p| p.starts_with('-')).unwrap_or("-0,0");
                old = old_part
                    .trim_start_matches('-')
                    .split(',')
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1);
                prev_old = None;
                continue;
            }
            if line.starts_with('+') && !line.starts_with("+++") {
                let before = prev_old.unwrap_or(old - 1);
                targets.push(before);
                targets.push(before + 1);
            } else if line.starts_with('-') && !line.starts_with("---") {
                targets.push(old);
                prev_old = Some(old);
                old += 1;
            } else if line.starts_with(' ') {
                prev_old = Some(old);
                old += 1;
            }
        }
        if targets.is_empty() {
            continue;
        }
        // The blame of the file at T's parent: one hash per line, in order.
        let Some(blame) = git_out(repo, &["blame", "--line-porcelain", &format!("{t}^"), "--", f])
        else {
            continue;
        };
        let mut lines: Vec<String> = Vec::new();
        for line in blame.lines() {
            if line.len() >= 41
                && line.as_bytes()[..40].iter().all(|b| b.is_ascii_hexdigit())
                && line.as_bytes()[40] == b' '
            {
                lines.push(line[..40].trim_start_matches('^').to_string());
            }
        }
        for n in targets {
            if n >= 1 && (n as usize) <= lines.len() {
                if o_set.contains(lines[n as usize - 1].as_str()) {
                    return true;
                }
            }
        }
    }
    false
}

/// True when T's added lines contain, as a whole word, a name that a commit
/// of O defined in its added lines and that did not exist in the repository
/// before that commit. The names come from the files of O and the added
/// lines from the files of T: the files each task counts.
fn uses_new(repo: &Path, t: &str, o: &[(String, Vec<String>)], t_files: &[String]) -> bool {
    let mut names: HashSet<String> = HashSet::new();
    for (h, h_files) in o {
        for f in h_files {
            let Some(diff) = git_out(repo, &["diff", "--no-renames", "--format=", &format!("{h}^"), h, "--", f])
            else {
                continue;
            };
            for line in diff.lines() {
                if line.starts_with('+') && !line.starts_with("+++") {
                    for name in defined_names(&line[1..]) {
                        // The name did not exist in the repository before
                        // this commit: git grep finds no whole-word match.
                        if !git_ok(repo, &["grep", "-qw", &name, &format!("{h}^")]) {
                            names.insert(name);
                        }
                    }
                }
            }
        }
    }
    if names.is_empty() {
        return false;
    }
    let mut added: Vec<String> = Vec::new();
    for f in t_files {
        let Some(diff) = git_out(repo, &["diff", "--no-renames", "--format=", &format!("{t}^"), t, "--", f])
        else {
            continue;
        };
        for line in diff.lines() {
            if line.starts_with('+') && !line.starts_with("+++") {
                added.push(line[1..].to_string());
            }
        }
    }
    names.iter().any(|name| added.iter().any(|l| contains_word(l, name)))
}

/// The names a line defines: the word after fn, struct, enum, trait, const,
/// static, type or mod, when it is a name and not another keyword.
fn defined_names(line: &str) -> Vec<String> {
    const KEYWORDS: [&str; 8] = ["fn", "struct", "enum", "trait", "const", "static", "type", "mod"];
    let words: Vec<&str> = line
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = Vec::new();
    for (i, w) in words.iter().enumerate() {
        if !KEYWORDS.contains(w) {
            continue;
        }
        if let Some(&name) = words.get(i + 1) {
            let starts = name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_');
            if starts && !KEYWORDS.contains(&name) {
                out.push(name.to_string());
            }
        }
    }
    out
}

/// True when the word appears as a whole word in the line.
fn contains_word(line: &str, name: &str) -> bool {
    line.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|w| w == name)
}

/// git in `repo`: Some(stdout) when it succeeds, None otherwise. Only
/// reading commands run here: diff, blame, grep.
fn git_out(repo: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).current_dir(repo).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// git in `repo`: true when it succeeds.
fn git_ok(repo: &Path, args: &[&str]) -> bool {
    Command::new("git").args(args).current_dir(repo).output().map(|o| o.status.success()).unwrap_or(false)
}

fn write_min(lines: u64) -> f64 {
    if lines < 40 {
        1.2
    } else if lines < 150 {
        3.5
    } else if lines < 400 {
        5.3
    } else {
        9.0
    }
}