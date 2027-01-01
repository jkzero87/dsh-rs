//! direct — the plan of a `go` request that is already divided: the same
//! form as a divided request, an introduction, an optional CONTRACT block
//! before TASK 1, then one or more TASK blocks, then an optional RULES.
//! When the request carries the form, [`plan`] builds the [`Plan`]
//! itself: no planner call and no coverage check. No TASK line at all,
//! or a single TASK line whose FILES line does not follow, is not the
//! divided form: Ok(None), the planner plans it. A TASK line not followed by a FILES
//! line, numbers not 1, 2, 3... in order, an empty title or an empty files
//! list are an Err naming the reason. A file in a folder that does not
//! exist yet is fine, because a task may create it. The
//! CONTRACT text goes to every task, before the text of the task. After the
//! FILES line three optional lines may come in any order: "NEEDS: 1, 2", the
//! numbers of earlier tasks the task cannot start without — they count from
//! the form's 1, and the plan counts from 0, a number that is not an
//! earlier task an Err — "REVIEW: yes", which makes the task reviewed, every
//! other task is not reviewed — and "READ: path#name, path#name", the code
//! the task needs: [`crate::kit::item`] finds each item in the repo, the
//! code goes after the text of the task and before the RULES text under
//! "CODE YOU NEED". In [`plan`], the request divided by a person, a spec
//! that cannot be read is an Err "TASK n: <reason>", so a task with missing
//! code never starts; in [`cut`], the planner's answer, a spec that cannot
//! be read is skipped with one line on stderr, "dsh-pair: TASK n: READ
//! skipped: <reason>", and the other specs of the task keep their code;
//! when no spec of the task is left, its text has no "CODE YOU NEED" block.
//! Tasks may share files: they are
//! pieces of one module, and the board keeps them in order. The built plan
//! goes through the checks the plan has today: it is serialized to JSON and
//! [`Plan::parse`] runs on it, keeping its faults as the Err reason. A task
//! another task needs says what it gives: the CONTRACT text, or the title
//! of the task when there is no contract. [`cut`] reads the same form from
//! a planner's answer: the lines that start with three backticks are
//! dropped first, one TASK block is enough, and a file in a folder that
//! does not exist yet is fine, because a task may create it.

use std::path::Path;

use crate::plan::{Plan, PlanTask};

/// The plan of a request already divided into TASK blocks, or None when
/// the request is not the divided form and the planner must plan it. Err
/// when the request carries TASK lines with a broken form, one sentence
/// naming the reason.
pub fn plan(request: &str, repo: &Path) -> Result<Option<Plan>, String> {
    let lines: Vec<&str> = request.lines().collect();
    build(&lines, repo, false)
}

/// The plan of a planner's answer written in the divided form: the same
/// body as [`plan`], with the lines that start with three backticks dropped
/// first, one TASK block enough, and a file in a folder that does not
/// exist yet fine, because a task may create it. A piece whose files are
/// all test files goes inside the piece with code of its place, because a
/// change and its tests are one piece and each is red without the other;
/// when there is no piece with code in its place, or the merge would make
/// a piece need itself or a later one, it stays as it is. A READ spec that
/// [`crate::kit::item`] cannot find is skipped with one line on stderr,
/// "dsh-pair: TASK n: READ skipped: <reason>", and the other specs of the
/// task keep their code; when no spec of the task is left, its text has no
/// "CODE YOU NEED" block.
pub fn cut(answer: &str, repo: &Path) -> Result<Option<Plan>, String> {
    let kept: Vec<String> = answer
        .lines()
        .filter(|l| !l.starts_with("```"))
        .map(String::from)
        .collect();
    let kept_refs: Vec<&str> = kept.iter().map(String::as_str).collect();
    let merged = merge_test_pieces(&kept_refs);
    let merged_refs: Vec<&str> = merged.iter().map(String::as_str).collect();
    build(&merged_refs, repo, true)
}

/// Whether a file is a test file: a folder named tests is in its path, or
/// its name ends in _test.rs or _tests.rs.
fn is_test_file(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    if name.ends_with("_test.rs") || name.ends_with("_tests.rs") {
        return true;
    }
    match file.rsplit_once('/') {
        Some((dirs, _)) => dirs.split('/').any(|d| d == "tests"),
        None => false,
    }
}

/// The place of a file: the first folder of its path, or the first two
/// when the path begins with crates/. Empty when it has no folder.
fn place_of(file: &str) -> String {
    let comps: Vec<&str> = file.split('/').collect();
    if comps.len() < 2 {
        return String::new();
    }
    let take = if comps[0] == "crates" {
        2.min(comps.len() - 1)
    } else {
        1
    };
    comps[..take].join("/")
}

/// One piece of the divided form, parsed from the lines: enough to merge
/// the pieces that hold only tests into the pieces that hold code.
struct CutPiece {
    title: String,
    files: Vec<String>,
    /// The numbers as written in the form, counting from 1.
    needs: Vec<usize>,
    review: Option<String>,
    /// The specs of each READ line, in order.
    reads: Vec<String>,
    /// The lines of the text, trimmed at the ends.
    text: Vec<String>,
}

/// Whether a piece has code: at least one of its files is not a test file.
fn has_code(p: &CutPiece) -> bool {
    !p.files.is_empty() && p.files.iter().any(|f| !is_test_file(f))
}

/// The pieces of the divided form in `lines`, with the end line of each
/// piece and the line of the first TASK, or None when the form is broken
/// and [`build`] must report the fault.
fn parse_pieces(lines: &[&str]) -> Option<(Vec<CutPiece>, Vec<usize>, usize)> {
    let tasks: Vec<usize> = (0..lines.len())
        .filter(|&i| task_of(lines[i]).is_some())
        .collect();
    if tasks.is_empty() {
        return None;
    }
    let mut pieces = Vec::new();
    let mut ends = Vec::new();
    for &i in &tasks {
        let (_, title) = task_of(lines[i]).expect("a task line has its number");
        let files_line = i + 1;
        if files_line >= lines.len() || !lines[files_line].starts_with("FILES: ") {
            return None;
        }
        let files: Vec<String> = lines[files_line]["FILES: ".len()..]
            .split(',')
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(String::from)
            .collect();
        let mut needs: Vec<usize> = Vec::new();
        let mut review: Option<String> = None;
        let mut reads: Vec<String> = Vec::new();
        let mut j = files_line + 1;
        while j < lines.len() {
            if let Some(rest) = lines[j].strip_prefix("NEEDS:") {
                needs.extend(
                    rest.split(',')
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .filter_map(|p| p.parse::<usize>().ok()),
                );
                j += 1;
            } else if lines[j].starts_with("REVIEW:") {
                review = Some(lines[j].to_string());
                j += 1;
            } else if let Some(rest) = lines[j].strip_prefix("READ:") {
                reads.push(rest.trim().to_string());
                j += 1;
            } else {
                break;
            }
        }
        let end = (j..lines.len())
            .find(|&k| is_marker(lines[k]))
            .unwrap_or(lines.len());
        let text: Vec<String> = lines[j..end]
            .iter()
            .map(|l| l.to_string())
            .collect();
        // Trim the empty lines at the ends of the text.
        let mut text = text;
        while text.first().map(|s| s.trim().is_empty()).unwrap_or(false) {
            text.remove(0);
        }
        while text.last().map(|s| s.trim().is_empty()).unwrap_or(false) {
            text.pop();
        }
        pieces.push(CutPiece {
            title,
            files,
            needs,
            review,
            reads,
            text,
        });
        ends.push(end);
    }
    Some((pieces, ends, tasks[0]))
}

/// A piece whose files are all test files goes inside the piece with code
/// of its place: the closest earlier one, else the first later one. The
/// files are added, the text goes at the end under the title, the needs
/// are added, and the numbers in the needs of the other pieces are
/// corrected to the pieces that remain. It stays as it is when there is
/// no piece with code in its place, or when the merged piece would need
/// itself or a later one.
fn merge_test_pieces(lines: &[&str]) -> Vec<String> {
    let (mut pieces, ends, first_task) = match parse_pieces(lines) {
        Some(p) => p,
        None => return lines.iter().map(|s| s.to_string()).collect(),
    };
    let n = pieces.len();
    // For each piece: the index of the code piece that absorbed it when it
    // is a tests-only piece that merged, else None; whether it was removed.
    let mut absorber: Vec<Option<usize>> = vec![None; n];
    let mut removed = vec![false; n];
    for t in 0..n {
        // A tests-only piece: files not empty and none of them code.
        if pieces[t].files.is_empty() || has_code(&pieces[t]) {
            continue;
        }
        let place = place_of(&pieces[t].files[0]);
        let mut c: Option<usize> = None;
        for k in (0..t).rev() {
            if has_code(&pieces[k]) && place_of(&pieces[k].files[0]) == place {
                c = Some(k);
                break;
            }
        }
        if c.is_none() {
            for k in (t + 1)..n {
                if has_code(&pieces[k]) && place_of(&pieces[k].files[0]) == place {
                    c = Some(k);
                    break;
                }
            }
        }
        let ci = match c {
            Some(ci) => ci,
            None => continue,
        };
        // The merged needs: the needs of both pieces. A need of the code
        // piece on the tests piece would be a need on itself once merged,
        // so the merge does not happen.
        let t_files = pieces[t].files.clone();
        let t_needs = pieces[t].needs.clone();
        let t_reads = pieces[t].reads.clone();
        let t_review = pieces[t].review.clone();
        let t_text = pieces[t].text.clone();
        let mut merged_needs: Vec<usize> = pieces[ci].needs.clone();
        merged_needs.extend(t_needs.iter().copied());
        if merged_needs.contains(&(ci + 1))
            || merged_needs.contains(&(t + 1))
            || merged_needs.iter().any(|&m| m > ci + 1)
        {
            continue;
        }
        pieces[ci].files.extend(t_files);
        pieces[ci].needs = merged_needs;
        pieces[ci].reads.extend(t_reads);
        if pieces[ci].review.is_none() {
            pieces[ci].review = t_review;
        }
        if !t_text.is_empty() {
            if !pieces[ci].text.is_empty() {
                pieces[ci].text.push(String::new());
            }
            pieces[ci].text.extend(t_text);
        }
        removed[t] = true;
        absorber[t] = Some(ci);
    }
    // The numbers of the pieces that remain: 1, 2, 3... in order.
    let mut new_num: Vec<usize> = vec![0; n];
    let mut k = 1;
    for i in 0..n {
        if !removed[i] {
            new_num[i] = k;
            k += 1;
        }
    }
    // The lines of the form, rebuilt: the lines before the first TASK (the
    // introduction and the CONTRACT) and the lines after the last piece
    // (the RULES) stay as they are; each need points to the piece that
    // remains that holds the code it named, or to the piece that absorbed
    // it when that piece was removed.
    let mut out: Vec<String> = lines[..first_task].iter().map(|s| s.to_string()).collect();
    for i in 0..n {
        if removed[i] {
            continue;
        }
        let p = &pieces[i];
        if !out.is_empty() && !out.last().map(|s| s.trim().is_empty()).unwrap_or(false) {
            out.push(String::new());
        }
        out.push(format!("TASK {}: {}", new_num[i], p.title));
        out.push(format!("FILES: {}", p.files.join(", ")));
        let mut needs: Vec<usize> = Vec::new();
        for &m in &p.needs {
            let idx = m - 1;
            let target = if removed[idx] {
                absorber[idx].expect("a removed piece has its absorber")
            } else {
                idx
            };
            let nn = new_num[target];
            if !needs.contains(&nn) {
                needs.push(nn);
            }
        }
        needs.sort_unstable();
        if !needs.is_empty() {
            out.push(format!(
                "NEEDS: {}",
                needs
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some(r) = &p.review {
            out.push(r.clone());
        }
        if !p.reads.is_empty() {
            out.push(format!("READ: {}", p.reads.join(", ")));
        }
        let text = p.text.join("\n");
        if !text.trim().is_empty() {
            out.push(text);
        }
    }
    let last_end = ends.last().copied().unwrap_or(first_task);
    out.extend(lines[last_end..].iter().map(|s| s.to_string()));
    out
}

/// The body [`plan`] and [`cut`] share: the divided form in `lines`
/// becomes a plan. [`cut`] takes one TASK block freely; [`plan`] takes
/// one only when its FILES line follows. A file in a folder that does
/// not exist yet is fine, because a task may create it.
fn build(
    lines: &[&str],
    repo: &Path,
    single_ok: bool,
) -> Result<Option<Plan>, String> {
    // The TASK lines, in order: a line counts only at the start of a line,
    // never indented.
    let tasks: Vec<usize> = (0..lines.len())
        .filter(|&i| task_of(lines[i]).is_some())
        .collect();
    // No TASK line at all: not the divided form, the planner plans it.
    // [`plan`] takes a single TASK block only when its FILES line
    // follows; one TASK line without it may be plain prose, Ok(None).
    // [`cut`] takes one TASK block freely.
    let files_follows = tasks.len() == 1
        && tasks[0] + 1 < lines.len()
        && lines[tasks[0] + 1].starts_with("FILES: ");
    if tasks.is_empty() || (!single_ok && tasks.len() < 2 && !files_follows) {
        return Ok(None);
    }
    // The numbers go 1, 2, 3... in order.
    for (pos, &i) in tasks.iter().enumerate() {
        let (n, _) = task_of(lines[i]).expect("a task line has its number");
        if n != pos + 1 {
            return Err("the task numbers are not 1, 2, 3... in order".to_string());
        }
    }
    // The CONTRACT block: the word alone at the start of a line, before the
    // first TASK line, with what the modules share. Its text goes to every
    // task, before the text of the task. A CONTRACT line at or after the
    // first TASK line is a broken form.
    let contract_at = (0..tasks[0]).find(|&i| lines[i].trim_end() == "CONTRACT");
    if lines[tasks[0]..].iter().any(|l| l.trim_end() == "CONTRACT") {
        return Err("the CONTRACT line must come before the first TASK line".to_string());
    }
    let contract_text = match contract_at {
        None => String::new(),
        Some(at) => {
            let end = (at + 1..tasks[0])
                .find(|&j| is_marker(lines[j]))
                .unwrap_or(tasks[0]);
            lines[at + 1..end].join("\n").trim().to_string()
        }
    };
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
        // The three optional lines after the FILES line, in any order, each
        // counting only at the start of a line: NEEDS, the numbers of
        // earlier tasks the task cannot start without; REVIEW: yes; and
        // READ, the path#name specs whose code the task needs. The NEEDS
        // numbers count from the form's 1; the plan counts from 0, so a
        // need is one less. A number that is not an earlier task is an Err.
        let mut needs: Vec<usize> = Vec::new();
        let mut review = false;
        let mut reads: Vec<String> = Vec::new();
        let mut j = files_line + 1;
        while j < lines.len() {
            if let Some(rest) = lines[j].strip_prefix("NEEDS:") {
                let mut any = false;
                for part in rest.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                    any = true;
                    let m: usize = part
                        .parse()
                        .map_err(|_| format!("TASK {n}: NEEDS \"{part}\" is not a number"))?;
                    if m == 0 || m >= n {
                        return Err(format!("TASK {n}: NEEDS {m} is not an earlier task"));
                    }
                    needs.push(m - 1);
                }
                if !any {
                    return Err(format!("TASK {n}: NEEDS has no numbers"));
                }
                j += 1;
            } else if let Some(rest) = lines[j].strip_prefix("REVIEW:") {
                review = rest.trim().eq_ignore_ascii_case("yes");
                j += 1;
            } else if let Some(rest) = lines[j].strip_prefix("READ:") {
                reads.extend(
                    rest.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from),
                );
                j += 1;
            } else {
                break;
            }
        }
        // The text of the task: the lines up to the next marker line.
        let end = (j..lines.len())
            .find(|&k| is_marker(lines[k]))
            .unwrap_or(lines.len());
        let text = lines[j..end].join("\n").trim().to_string();
        // The code the task needs: each READ spec goes through
        // [`crate::kit::item`]. In [`plan`], the request divided by a
        // person, an Err of item is an Err of the plan, "TASK n: <reason>",
        // so a task with missing code never starts. In [`cut`], the
        // planner's answer, a spec that item cannot find is skipped with
        // one line on stderr, "dsh-pair: TASK n: READ skipped: <reason>",
        // and the other specs of the task keep their code; when no spec of
        // the task is left, its text has no "CODE YOU NEED" block. The
        // block is the line "CODE YOU NEED", the line that tells the agent
        // to read only those lines again before an edit, then the items,
        // an empty line between them.
        let mut code_block = String::new();
        if !reads.is_empty() {
            let mut items = String::new();
            let mut kept = 0;
            for spec in &reads {
                let code = match crate::kit::item(repo, spec) {
                    Ok(code) => code,
                    Err(reason) => {
                        if single_ok {
                            eprintln!("dsh-pair: TASK {n}: READ skipped: {reason}");
                            continue;
                        }
                        return Err(format!("TASK {n}: {reason}"));
                    }
                };
                kept += 1;
                items.push_str("\n\n");
                items.push_str(&code);
                // After the code of the item, the card that says who uses
                // it: the name is the part after "#", and the files of the
                // repo outside the FILES of this task that use the name go
                // on one line.
                if let Some((_, name)) = spec.rsplit_once('#') {
                    let used = crate::kit::used_in(repo, name);
                    let others: Vec<&str> = used
                        .iter()
                        .map(String::as_str)
                        .filter(|f| !files.iter().any(|x| x == f))
                        .collect();
                    if !others.is_empty() {
                        items.push_str("\nAlso used in: ");
                        items.push_str(&others.join(", "));
                        items.push_str(
                            ". If your change breaks one of them on purpose, \
                             make the smallest edit there too, unless STATES \
                             says that the other agent has it.",
                        );
                    }
                }
            }
            if kept > 0 {
                code_block.push_str("CODE YOU NEED\n");
                code_block.push_str(
                    "This is the code when the run started. Before an edit, read only those \
                     lines again; do not read the whole file.",
                );
                code_block.push_str(&items);
            }
        }
        // The request: the CONTRACT text first, then the text of the task,
        // then the code block, then the RULES text.
        let mut parts: Vec<&str> = Vec::new();
        if !contract_text.is_empty() {
            parts.push(&contract_text);
        }
        if !text.is_empty() {
            parts.push(&text);
        }
        if !code_block.is_empty() {
            parts.push(&code_block);
        }
        if !rules_text.is_empty() {
            parts.push(&rules_text);
        }
        let request = parts.join("\n\n");
        titles.push(title.clone());
        all_files.push(files.clone());
        built.push(PlanTask {
            id: None,
            title,
            request,
            files,
            needs,
            minutes: 10.0,
            review,
            gives: String::new(),
            proves: None,
        });
    }
    // A task another task needs must say what it gives: the CONTRACT text,
    // or the title of the task when there is no contract.
    let mut needed = vec![false; built.len()];
    for task in &built {
        for need in &task.needs {
            needed[*need] = true;
        }
    }
    for (id, task) in built.iter_mut().enumerate() {
        if needed[id] {
            task.gives = if contract_text.is_empty() {
                task.title.clone()
            } else {
                contract_text.clone()
            };
        }
    }
    // The goal is the introduction — the lines before the first marker
    // line — or the titles joined with "; " when there is none, so no
    // agent gets the text of the other task.
    let first_marker = contract_at
        .into_iter()
        .chain(rules_at)
        .filter(|&p| p < tasks[0])
        .min()
        .unwrap_or(tasks[0]);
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

/// A marker line: a TASK line, or the RULES or CONTRACT line alone, or a
/// NEEDS, REVIEW or READ line, at the start of a line, never indented.
fn is_marker(line: &str) -> bool {
    task_of(line).is_some()
        || line.trim_end() == "RULES"
        || line.trim_end() == "CONTRACT"
        || line.starts_with("NEEDS:")
        || line.starts_with("REVIEW:")
        || line.starts_with("READ:")
}

#[cfg(test)]
mod tests {
    use super::{cut, plan};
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
    /// text, 10 minutes, review false (no REVIEW line), no needs, files
    /// split on commas and trimmed.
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
            assert!(!task.review);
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

    /// "a file that does not exist yet is fine": a task on a new file in
    /// the repo root and on a new file in an existing folder plans
    /// itself.
    #[test]
    fn a_file_that_does_not_exist_yet_is_fine() {
        let t = TempRepo::new("new-file");
        let request = "TASK 1: one\nFILES: new.txt\nWrite it.\n\nTASK 2: two\nFILES: sub/two.txt\nWrite it.";
        assert!(plan(request, t.path()).unwrap().is_some());
    }

    /// "a one-TASK request with its FILES line is the divided form": it
    /// plans itself. A single TASK line without its FILES line may be
    /// plain prose, Ok(None), the planner plans it; the same for no TASK
    /// line at all.
    #[test]
    fn a_single_task_with_files_plans_itself_and_a_bare_line_and_no_task_go_to_the_planner() {
        let t = TempRepo::new("single");
        let one = "TASK 1: one\nFILES: a.txt\nWrite a.";
        assert!(plan(one, t.path()).unwrap().is_some());
        assert_eq!(plan("TASK 1: one\nWrite a.", t.path()).unwrap(), None);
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
    /// its FILES line and an indented second one plans itself.
    #[test]
    fn a_task_without_its_files_line_is_an_err_and_indented_lines_do_not_count() {
        let t = TempRepo::new("no-files");
        let request = "TASK 1: one\nWrite a.\n\nTASK 2: two\nFILES: b.txt\nWrite b.";
        let err = plan(request, t.path()).unwrap_err();
        assert!(err.contains("FILES"), "the reason does not name the FILES line: {err}");
        let indented = "TASK 1: one\nFILES: a.txt\nWrite a.\n\n  TASK 2: two\nFILES: b.txt\nWrite b.";
        assert!(plan(indented, t.path()).unwrap().is_some());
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

    /// "two tasks sharing a file make a direct plan": they are pieces of
    /// one module, and the board keeps them in order.
    #[test]
    fn two_tasks_sharing_a_file_make_a_direct_plan() {
        let t = TempRepo::new("shared");
        let request = "TASK 1: one\nFILES: a.txt\nWrite a.\n\nTASK 2: two\nFILES: a.txt, b.txt\nWrite b.";
        let p = plan(request, t.path()).unwrap().expect("no plan");
        assert_eq!(p.tasks.len(), 2);
        assert!(p.tasks[0].files.contains(&"a.txt".to_string()));
        assert!(p.tasks[1].files.contains(&"a.txt".to_string()));
    }

    /// "a file in a folder that does not exist yet is fine, as it is in
    /// cut": a task may create the folder, the plan is built itself.
    #[test]
    fn a_file_whose_folder_does_not_exist_yet_plans_itself() {
        let t = TempRepo::new("no-folder");
        let request = "TASK 1: one\nFILES: missing/a.txt\nWrite a.\n\nTASK 2: two\nFILES: b.txt\nWrite b.";
        assert!(plan(request, t.path()).unwrap().is_some());
    }

    /// "a planner's answer with a sentence before TASK 1, fences around
    /// it and one single task gives a plan of one task": the fence lines
    /// are dropped, the introduction is the goal.
    #[test]
    fn cut_with_fences_and_a_single_task_gives_a_plan_of_one_task() {
        let t = TempRepo::new("cut-fences");
        let answer = "Here is the plan:\n\
```
TASK 1: one\n\
FILES: sub/one.txt\n\
Write a.\n\
```\n";
        let p = cut(answer, t.path()).unwrap().expect("no plan");
        assert_eq!(p.goal, "Here is the plan:");
        assert_eq!(p.tasks.len(), 1);
        assert_eq!(p.tasks[0].title, "one");
        assert_eq!(p.tasks[0].files, vec!["sub/one.txt".to_string()]);
        assert_eq!(p.tasks[0].request, "Write a.");
    }

    /// "a change and the tests that use it are one piece": app/src/a.rs in
    /// piece 1 and app/src/layout_test.rs in piece 2 give one piece with
    /// both files, the tests of the piece never go to another piece.
    #[test]
    fn cut_puts_the_tests_of_a_change_inside_the_piece_with_the_code() {
        let t = TempRepo::new("cut-tests-join");
        let answer = "TASK 1: code\n\
 FILES: app/src/a.rs\n\
 Write a.\n\
 \n\
 TASK 2: tests\n\
 FILES: app/src/layout_test.rs\n\
 Write the tests.";
        let p = cut(answer, t.path()).unwrap().expect("no plan");
        assert_eq!(p.tasks.len(), 1, "the tests did not join the code: {:?}", p.tasks);
        assert_eq!(
            p.tasks[0].files,
            vec!["app/src/a.rs".to_string(), "app/src/layout_test.rs".to_string()]
        );
        assert!(p.tasks[0].request.contains("Write a."));
        assert!(p.tasks[0].request.contains("Write the tests."));
    }

    /// "a piece with only tests in another crate stays alone": the place
    /// has no piece with code, so the tests piece is not merged.
    #[test]
    fn cut_keeps_a_tests_piece_of_another_crate_alone() {
        let t = TempRepo::new("cut-tests-alone");
        let answer = "TASK 1: code\n\
 FILES: app/src/a.rs\n\
 Write a.\n\
 \n\
 TASK 2: tests\n\
 FILES: crates/other/tests/x_test.rs\n\
 Write the tests.";
        let p = cut(answer, t.path()).unwrap().expect("no plan");
        assert_eq!(p.tasks.len(), 2, "the tests piece did not stay alone: {:?}", p.tasks);
        assert_eq!(p.tasks[0].files, vec!["app/src/a.rs".to_string()]);
        assert_eq!(p.tasks[1].files, vec!["crates/other/tests/x_test.rs".to_string()]);
        assert_eq!(p.tasks[1].request, "Write the tests.");
    }

    /// "a READ that cannot be found in cut is skipped, not an Err": the
    /// bad spec of the task costs one line on stderr, and the good spec of
    /// the same task keeps its code under "CODE YOU NEED".
    #[test]
    fn cut_with_a_read_that_cannot_be_found_skips_it_and_keeps_the_other_spec() {
        let t = TempRepo::new("cut-bad-read");
        std::fs::write(
            t.path().join("sub/mod.rs"),
            "fn alpha() -> u32 {\n    1\n}\n",
        )
        .unwrap();
        let answer = "TASK 1: one\n\
 FILES: a.txt\n\
 READ: sub/mod.rs#alpha, sub/mod.rs#gamma\n\
 Write a.";
        let p = cut(answer, t.path()).unwrap().expect("no plan");
        assert!(
            p.tasks[0].request.contains("CODE YOU NEED"),
            "no CODE YOU NEED block: {}",
            p.tasks[0].request
        );
        assert!(
            p.tasks[0].request.contains("fn alpha()"),
            "the good spec lost its code: {}",
            p.tasks[0].request
        );
    }

    /// "a READ with a name that does not exist gives an Err with \"TASK
    /// 1\" in plan": the request divided by a person keeps the Err, and
    /// the Err names the task.
    #[test]
    fn plan_with_a_read_that_cannot_be_found_is_an_err_naming_the_task() {
        let t = TempRepo::new("plan-bad-read");
        std::fs::write(
            t.path().join("sub/mod.rs"),
            "fn alpha() -> u32 {\n    1\n}\n",
        )
        .unwrap();
        let request = "TASK 1: one\n\
 FILES: a.txt\n\
 READ: sub/mod.rs#gamma\n\
 Write a.";
        let err = plan(request, t.path()).unwrap_err();
        assert!(err.contains("TASK 1"), "the Err does not name the task: {err}");
    }
}