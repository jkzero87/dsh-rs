//! direct — the plan of a `go` request that is already divided: the same
//! form as a divided request, an introduction, then two or more TASK
//! blocks, then an optional RULES. When the request carries the form with
//! two or more TASK blocks, [`plan`] builds the [`Plan`] itself: no
//! planner call and no coverage check. No TASK line at all, or a single
//! TASK block, is not the divided form: Ok(None), the planner plans it. A
//! TASK line not followed by a FILES line, numbers not 1, 2, 3... in
//! order, an empty title or an empty files list are an Err naming the
//! reason. Two tasks that share a file, or a file whose folder does not
//! exist in the repo, are not direct either: Ok(None), the planner plans
//! it. The built plan goes through the checks the plan has today: it is
//! serialized to JSON and [`Plan::parse`] runs on it, keeping its faults
//! as the Err reason.

use std::path::Path;

use crate::plan::{Plan, PlanTask};

/// The plan of a request already divided into TASK blocks, or None when
/// the request is not the divided form and the planner must plan it. Err
/// when the request carries TASK lines with a broken form, one sentence
/// naming the reason.
pub fn plan(request: &str, repo: &Path) -> Result<Option<Plan>, String> {
    let lines: Vec<&str> = request.lines().collect();
    // The TASK lines, in order: a line counts only at the start of a line,
    // never indented.
    let tasks: Vec<usize> = (0..lines.len())
        .filter(|&i| task_of(lines[i]).is_some())
        .collect();
    // No TASK line at all, or a single TASK block: not the divided form,
    // the planner plans it.
    if tasks.len() < 2 {
        return Ok(None);
    }
    // The numbers go 1, 2, 3... in order.
    for (pos, &i) in tasks.iter().enumerate() {
        let (n, _) = task_of(lines[i]).expect("a task line has its number");
        if n != pos + 1 {
            return Err("the task numbers are not 1, 2, 3... in order".to_string());
        }
    }
    // The RULES line, alone at the start of a line: the text after it, up
    // to the next marker line or the end, is for every task.
    let rules_at = lines.iter().position(|l| l.trim_end() == "RULES");
    let rules_text = match rules_at {
        None => String::new(),
        Some(at) => {
            let end = (at + 1..lines.len())
                .find(|&j| is_marker(lines[j]))
                .unwrap_or(lines.len());
            lines[at + 1..end].join("\n").trim().to_string()
        }
    };
    let mut titles: Vec<String> = Vec::new();
    let mut all_files: Vec<Vec<String>> = Vec::new();
    let mut built: Vec<PlanTask> = Vec::new();
    for &i in tasks.iter() {
        let (n, title) = task_of(lines[i]).expect("a task line has its number");
        // The next line is the FILES line.
        let files_line = i + 1;
        if files_line >= lines.len() || !lines[files_line].starts_with("FILES: ") {
            return Err(format!("TASK {n} is not followed by a FILES line"));
        }
        if title.is_empty() {
            return Err(format!("TASK {n} has an empty title"));
        }
        // The files, split on commas and trimmed.
        let files: Vec<String> = lines[files_line]["FILES: ".len()..]
            .split(',')
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(String::from)
            .collect();
        if files.is_empty() {
            return Err(format!("TASK {n} has an empty files list"));
        }
        // The text of the task: the lines up to the next marker line.
        let end = (files_line + 1..lines.len())
            .find(|&j| is_marker(lines[j]))
            .unwrap_or(lines.len());
        let text = lines[files_line + 1..end].join("\n").trim().to_string();
        let request = if rules_text.is_empty() {
            text
        } else if text.is_empty() {
            rules_text.clone()
        } else {
            format!("{text}\n\n{rules_text}")
        };
        titles.push(title.clone());
        all_files.push(files.clone());
        built.push(PlanTask {
            id: None,
            title,
            request,
            files,
            needs: Vec::new(),
            minutes: 10.0,
            review: true,
            gives: String::new(),
            proves: None,
        });
    }
    // Two tasks share a file: not direct, the planner plans it.
    for a in 0..all_files.len() {
        for b in a + 1..all_files.len() {
            if all_files[a].iter().any(|f| all_files[b].contains(f)) {
                return Ok(None);
            }
        }
    }
    // The folder of every file must exist in the repo: a file that does
    // not exist yet is fine, only its folder must; a path with no "/"
    // part has the repo root as folder.
    for files in &all_files {
        for file in files {
            let dir = match file.rsplit_once('/') {
                Some((dir, _)) => repo.join(dir),
                None => repo.to_path_buf(),
            };
            if !dir.is_dir() {
                return Ok(None);
            }
        }
    }
    // The goal is the introduction — the lines before the first marker
    // line — or the titles joined with "; " when there is none, so no
    // agent gets the text of the other task.
    let first_marker = match rules_at {
        Some(r) if r < tasks[0] => r,
        _ => tasks[0],
    };
    let intro = lines[..first_marker].join("\n").trim().to_string();
    let goal = if intro.is_empty() {
        titles.join("; ")
    } else {
        intro
    };
    let built = Plan {
        goal,
        tasks: built,
    };
    // The built plan goes through the checks the plan has today.
    let text = serde_json::to_string(&built)
        .map_err(|e| format!("the plan does not serialize: {e}"))?;
    match Plan::parse(&text) {
        Ok(_) => Ok(Some(built)),
        Err(faults) => Err(faults.join("; ")),
    }
}

/// The number and title of a TASK line: it starts with "TASK " at the
/// start of the line (never indented) and carries a number and a colon
/// before the title. None when it is not a TASK line.
fn task_of(line: &str) -> Option<(usize, String)> {
    let rest = line.strip_prefix("TASK ")?;
    let colon = rest.find(':')?;
    let number = rest[..colon].parse().ok()?;
    Some((number, rest[colon + 1..].trim().to_string()))
}

/// A marker line: a TASK line, or the RULES line alone, at the start of a
/// line, never indented.
fn is_marker(line: &str) -> bool {
    task_of(line).is_some() || line.trim_end() == "RULES"
}

#[cfg(test)]
mod tests {
    use super::plan;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A temporary repo folder with a `sub` folder inside, unique per
    /// test, removed when the test ends.
    struct TempRepo(PathBuf);

    impl TempRepo {
        fn new(name: &str) -> TempRepo {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "dsh-pair-direct-{name}-{}-{nanos}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("sub")).unwrap();
            TempRepo(root)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// "the divided form with an introduction and RULES plans itself": the
    /// goal is the introduction, each task's request carries the RULES
    /// text, 10 minutes, review true, no needs, files split on commas and
    /// trimmed.
    #[test]
    fn the_form_with_an_introduction_and_rules() {
        let t = TempRepo::new("intro-rules");
        let request = "Ship the lamp.\n\n\
 TASK 1: write a\n\
 FILES: a.txt, sub/one.rs\n\
 Write a.txt with the word a.\n\n\
 TASK 2: write b\n\
 FILES: b.txt\n\
 Write b.txt with the word b.\n\n\
 RULES\n\
 Run the tests you touch.";
        let p = plan(request, t.path()).unwrap().expect("no plan");
        assert_eq!(p.goal, "Ship the lamp.");
        assert_eq!(p.tasks.len(), 2);
        assert_eq!(p.tasks[0].title, "write a");
        assert_eq!(p.tasks[1].title, "write b");
        assert_eq!(p.tasks[0].files, vec!["a.txt", "sub/one.rs"]);
        assert_eq!(p.tasks[1].files, vec!["b.txt"]);
        for task in &p.tasks {
            assert_eq!(task.id, None);
            assert_eq!(task.minutes, 10.0);
            assert!(task.review);
            assert!(task.needs.is_empty());
            assert!(task.gives.is_empty());
            assert_eq!(task.proves, None);
            assert!(task.request.contains("Run the tests you touch."));
        }
        assert!(p.tasks[0].request.contains("Write a.txt with the word a."));
        assert!(p.tasks[1].request.contains("Write b.txt with the word b."));
    }

    /// "the divided form without an introduction joins the titles": the
    /// goal is the titles joined with "; ".
    #[test]
    fn the_form_without_an_introduction_joins_the_titles() {
        let t = TempRepo::new("no-intro");
        let request = "TASK 1: one\nFILES: a.txt\nWrite a.\n\nTASK 2: two\nFILES: b.txt\nWrite b.";
        let p = plan(request, t.path()).unwrap().expect("no plan");
        assert_eq!(p.goal, "one; two");
    }

    /// "the divided form without RULES": each task's request is its own
    /// text only.
    #[test]
    fn the_form_without_rules() {
        let t = TempRepo::new("no-rules");
        let request = "TASK 1: one\nFILES: a.txt\nWrite a.\n\nTASK 2: two\nFILES: b.txt\nWrite b.";
        let p = plan(request, t.path()).unwrap().expect("no plan");
        assert_eq!(p.tasks[0].request, "Write a.");
        assert_eq!(p.tasks[1].request, "Write b.");
    }

    /// "a file that does not exist yet is fine, only its folder must": a
    /// task on a new file in the repo root and on a new file in an
    /// existing folder plans itself.
    #[test]
    fn a_file_that_does_not_exist_yet_is_fine() {
        let t = TempRepo::new("new-file");
        let request = "TASK 1: one\nFILES: new.txt\nWrite it.\n\nTASK 2: two\nFILES: sub/two.txt\nWrite it.";
        assert!(plan(request, t.path()).unwrap().is_some());
    }

    /// "a one-TASK request is not the divided form": Ok(None), the
    /// planner plans it. The same for no TASK line at all.
    #[test]
    fn a_single_task_and_no_task_go_to_the_planner() {
        let t = TempRepo::new("single");
        let one = "TASK 1: one\nFILES: a.txt\nWrite a.";
        assert_eq!(plan(one, t.path()).unwrap(), None);
        assert_eq!(plan("ship the lamp, no blocks here", t.path()).unwrap(), None);
    }

    /// "wrong numbers go to the planner": the numbers are not 1, 2, 3...
    /// in order, an Err with the reason as one sentence.
    #[test]
    fn wrong_numbers_are_an_err() {
        let t = TempRepo::new("wrong-numbers");
        let request = "TASK 1: one\nFILES: a.txt\nWrite a.\n\nTASK 3: two\nFILES: b.txt\nWrite b.";
        let err = plan(request, t.path()).unwrap_err();
        assert!(err.contains("numbers"), "the reason does not name the numbers: {err}");
    }

    /// "a TASK line not followed by a FILES line is an Err", and an
    /// indented TASK line does not count: a single real TASK block with
    /// an indented second one goes to the planner.
    #[test]
    fn a_task_without_its_files_line_is_an_err_and_indented_lines_do_not_count() {
        let t = TempRepo::new("no-files");
        let request = "TASK 1: one\nWrite a.\n\nTASK 2: two\nFILES: b.txt\nWrite b.";
        let err = plan(request, t.path()).unwrap_err();
        assert!(err.contains("FILES"), "the reason does not name the FILES line: {err}");
        let indented = "TASK 1: one\nFILES: a.txt\nWrite a.\n\n  TASK 2: two\nFILES: b.txt\nWrite b.";
        assert_eq!(plan(indented, t.path()).unwrap(), None);
    }

    /// "an empty title and an empty files list are an Err".
    #[test]
    fn an_empty_title_and_an_empty_files_list_are_errs() {
        let t = TempRepo::new("empty");
        let no_title = "TASK 1:\nFILES: a.txt\nWrite a.\n\nTASK 2: two\nFILES: b.txt\nWrite b.";
        let err = plan(no_title, t.path()).unwrap_err();
        assert!(err.contains("title"), "the reason does not name the title: {err}");
        let no_files = "TASK 1: one\nFILES: ,\nWrite a.\n\nTASK 2: two\nFILES: b.txt\nWrite b.";
        let err = plan(no_files, t.path()).unwrap_err();
        assert!(err.contains("files"), "the reason does not name the files: {err}");
    }

    /// "two tasks sharing a file go to the planner": Ok(None), the
    /// planner plans it.
    #[test]
    fn two_tasks_sharing_a_file_go_to_the_planner() {
        let t = TempRepo::new("shared");
        let request = "TASK 1: one\nFILES: a.txt\nWrite a.\n\nTASK 2: two\nFILES: a.txt, b.txt\nWrite b.";
        assert_eq!(plan(request, t.path()).unwrap(), None);
    }

    /// "a file whose folder does not exist goes to the planner": Ok(None);
    /// the same file in an existing folder plans itself.
    #[test]
    fn a_file_whose_folder_does_not_exist_goes_to_the_planner() {
        let t = TempRepo::new("no-folder");
        let request = "TASK 1: one\nFILES: missing/a.txt\nWrite a.\n\nTASK 2: two\nFILES: b.txt\nWrite b.";
        assert_eq!(plan(request, t.path()).unwrap(), None);
    }
}