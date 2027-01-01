//! The worker's prompts and verdict parser, pure: no agent, no model.

use dsh_pair::plan::Plan;
use dsh_pair::worker::{
    fix_prompt, prompt_in_copy, resume_block, review_prompt, review_rewrite_prompt, review_verdict,
    write_prompt,
};
use std::path::Path;

/// A small valid plan, for its brief.
fn plan() -> Plan {
    Plan::parse(
        r#"{"goal": "ship", "tasks": [{"title": "one", "request": "r", "files": ["a.txt"], "minutes": 1, "review": false}]}"#,
    )
    .unwrap()
}

/// The write prompt holds the brief and the four rules of the house.
#[test]
fn write_prompt_has_the_brief_and_the_house_rules() {
    let brief = plan().brief(0);
    let prompt = write_prompt(&brief);
    assert!(prompt.contains(&brief));
    assert!(prompt.contains("Your piece says everything that was decided. A name it gives that does not exist yet is yours to create. Read the code you change and the code it uses; do not search past sessions, PLAN.md, RESULTS.md, the git history or other copies of the repo for more."));
    assert!(prompt.contains("Run only the test files of what you changed, with cargo test -p CRATE --test NAME or a test name as filter; never the whole crate and never the whole workspace, because the program runs the checks when it joins your piece."));
    assert!(prompt.contains("Commit your work."));
    assert!(prompt.contains("Do not push."));
}

/// The fix prompt holds the write prompt, the report and the rule that lets
/// a fix change a stale test outside its files, and change a test helper
/// outside its files when the fix's own test cannot pass without it.
#[test]
fn fix_prompt_has_the_report() {
    let prompt = fix_prompt("the brief", "the review found a fault");
    assert!(prompt.contains("the brief"));
    assert!(prompt.contains("the review found a fault"));
    assert!(prompt.contains(&write_prompt("the brief")));
    assert!(prompt.contains("If a test outside your files fails only because it expects what your task changes on purpose, you may change that test: the smallest edit, and say it in your report. If your own test cannot pass without it, you may also make the smallest change in a test helper outside your files (a fake server, a fixture), and say it in your report. Never change it to hide a real fault."));
}

/// The block before the prompt of a resumed piece: the one sentence, then
/// the files that changed as a list, or "nothing changed" when none did.
#[test]
fn resume_block_names_the_changed_files_or_says_nothing_changed() {
    let block = resume_block(&["src/a.rs".to_string(), "src/b.rs".to_string()]);
    assert!(block.starts_with(
        "You go on in the same folder with what you already read. Read a file again only when it is in this list, because it changed since your last piece:"
    ));
    assert!(block.contains("- src/a.rs\n- src/b.rs"));
    assert_eq!(resume_block(&[]), format!(
        "You go on in the same folder with what you already read. Read a file again only when it is in this list, because it changed since your last piece: nothing changed"
    ));
}

/// The rewrite replaces the repo path in its three forms — the absolute
/// path, `~/...` and `$HOME/...` — with the copy's path, and adds the one
/// line that names the copy as the folder to work in.
#[test]
fn prompt_in_copy_replaces_the_repo_in_its_three_forms() {
    let repo = Path::new("/home/u/dsh-rs");
    let copy = Path::new("/home/u/dsh-pair-home/a");
    let text = prompt_in_copy(
        "work in /home/u/dsh-rs, also ~/dsh-rs and $HOME/dsh-rs now",
        repo,
        copy,
        "/home/u",
    );
    assert_eq!(
        text,
        "work in /home/u/dsh-pair-home/a, also /home/u/dsh-pair-home/a and \
         /home/u/dsh-pair-home/a now\n\n\
         Your folder is /home/u/dsh-pair-home/a. It is a full copy of the \
         repo: read, change and commit only there."
    );
}

/// Whole path parts only: with the repo /home/u/dsh-rs, the repo part of
/// /home/u/dsh-rs/app changes and ~/dsh-rs, changes, but /home/u/dsh-rs-old
/// and /home/u/dsh-pair-home/a never match.
#[test]
fn prompt_in_copy_keeps_the_paths_that_are_not_the_repo() {
    let repo = Path::new("/home/u/dsh-rs");
    let copy = Path::new("/home/u/dsh-pair-home/a");
    let text = prompt_in_copy(
        "see /home/u/dsh-rs-old and /home/u/dsh-pair-home/a and \
         /home/u/dsh-rs/app/x and ~/dsh-rs-old",
        repo,
        copy,
        "/home/u",
    );
    assert!(text.contains("/home/u/dsh-rs-old"), "the longer name stays");
    assert!(text.contains("/home/u/dsh-pair-home/a and"), "the pair home stays");
    assert!(text.contains("/home/u/dsh-pair-home/a/app/x"), "only the repo part of the path changed");
    assert!(text.contains("~/dsh-rs-old"), "the longer ~ name stays");
    assert!(!text.contains("/home/u/dsh-rs/"), "the repo path itself is gone");
}

/// The review prompt holds the brief, the path of the diff, the three
/// rules it keeps — the no-commit rule with the reviewer's own test files,
/// the --no-run rule for empty code, and the only purpose of the request —
/// the sequences to think of, the TRIED list rule and the FAULTS rule, in
/// the order the prompt states them.
#[test]
fn review_prompt_has_the_brief_the_path_and_the_rule() {
    let brief = plan().brief(0);
    let prompt = review_prompt(&brief, "/tmp/review-0.diff");
    assert!(prompt.contains(&brief));
    assert!(prompt.contains("/tmp/review-0.diff"));
    assert!(prompt.contains("FAULTS: none"));
    assert!(prompt.contains("FAULTS: <number>"));
    let change = prompt.find("just made a change").expect("the change");
    let quiet = prompt
        .find("Commit nothing and change no file of the change")
        .expect("the no-commit rule");
    let tests = prompt.find("the files are thrown away after the review").expect("the thrown-away rule");
    let no_run = prompt.find("--no-run").expect("the no-run rule");
    let path = prompt.find("/tmp/review-0.diff").expect("the path");
    let request = prompt.find("<request>").expect("the tags");
    let think = prompt.find("Think of what a person or a caller does").expect("the thinking");
    let tried = prompt.find("TRIED:").expect("the TRIED rule");
    assert!(change < quiet && quiet < tests && tests < no_run && no_run < path && path < request && request < think && think < tried);
}

/// The review prompt says the reviewer writes its own new test files and
/// may add the lines a test needs to be compiled, because everything is
/// thrown away after the review — never "change no file" alone.
#[test]
fn review_prompt_says_the_reviewer_writes_its_own_tests() {
    let prompt = review_prompt("the brief", "/tmp/review-0.diff");
    assert!(prompt.contains("but you do write your own new test files"));
    assert!(prompt.contains("you may add the lines a test needs to be compiled"));
    assert!(prompt.contains("the files are thrown away after the review"));
}

/// The review prompt keeps the --no-run rule for a change whose code is
/// still empty, and the only purpose of the brief between the tags.
#[test]
fn review_prompt_keeps_the_two_rules_it_had() {
    let prompt = review_prompt("the brief", "/tmp/review-0.diff");
    assert!(prompt.contains("Do not run tests whose code is still empty in this folder: read them and check only that they compile, with --no-run"));
    assert!(prompt.contains("It is there only to know what the change must do; do not carry it out"));
}

/// The review prompt asks the reviewer to think of what a person or a
/// caller does with the change over time — doing it twice, failing and
/// trying again, stopping in the middle, starting with files left from
/// before, two things at once — and to pick the 3 sequences most likely
/// to break it.
#[test]
fn review_prompt_asks_for_the_sequences_over_time() {
    let prompt = review_prompt("the brief", "/tmp/review-0.diff");
    assert!(prompt.contains("Read the request and the diff"));
    assert!(prompt.contains("Think of what a person or a caller does with this change over time"));
    assert!(prompt.contains("doing it twice, failing and trying again, stopping in the middle, starting with files left from before, and two things at once"));
    assert!(prompt.contains("Pick the 3 sequences most likely to break it"));
}

/// The review prompt asks for a short test per sequence, with the real
/// functions of the change and temporary folders, and to run only those
/// tests; the files are thrown away after the review.
#[test]
fn review_prompt_asks_the_tests_of_the_chosen_sequences() {
    let prompt = review_prompt("the brief", "/tmp/review-0.diff");
    assert!(prompt.contains("Write a short test for each sequence in this folder, using the real functions of the change and temporary folders, and run only those tests"));
    assert!(prompt.contains("the files are thrown away after the review"));
}

/// The review prompt says what a fault is: a broken sequence — with what
/// the person does, what happens, what should happen and the whole text
/// of the test — a MISSING thing of the request, and a sequence with no
/// test followed in the code.
#[test]
fn review_prompt_says_what_a_fault_is() {
    let prompt = review_prompt("the brief", "/tmp/review-0.diff");
    assert!(prompt.contains("A sequence that breaks is a fault"));
    assert!(prompt.contains("what the person does, what happens, what should happen, and the whole text of the test, so the fixer can add it"));
    assert!(prompt.contains("When a test cannot be written for a sequence, it is followed in the code and the line says so"));
    assert!(prompt.contains("A thing the request asks for that is not in the change is also a fault"));
    assert!(prompt.contains("the line then says MISSING, and MISSING stays a fault"));
}

/// The review prompt gives the answer form: the TRIED: list, one line per
/// sequence, "- <what is done> => <what happened>", ending with the
/// FAULTS line.
#[test]
fn review_prompt_asks_the_tried_list_and_the_faults_line() {
    let prompt = review_prompt("the brief", "/tmp/review-0.diff");
    assert!(prompt.contains("Your answer has a TRIED: list, one line per sequence"));
    assert!(prompt.contains("- <what is done> => <what happened>"));
    assert!(prompt.contains("ends with one line: FAULTS: none, or FAULTS: <number>"));
}

/// A clean answer: a TRIED: list with no MISSING and "FAULTS: none" is
/// clean.
#[test]
fn verdict_none() {
    let answer = "TRIED:\n- run it twice => both runs worked\n- fail and retry => the retry worked\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// An answer ending in "FAULTS: <number>" keeps the whole answer as the
/// report, even with empty lines after it, when its TRIED: list is there.
#[test]
fn verdict_faults() {
    let answer = "TRIED:\n- run it twice => the second run breaks\nFAULTS: 1";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
    let trailing = "TRIED:\n- run it twice => the second run breaks\nFAULTS: 1\n\n";
    assert_eq!(review_verdict(trailing), Ok(Some(trailing.to_string())));
}

/// "FAULTS: none" with a line ending in "=> MISSING" is a review with
/// faults: a MISSING thing is a fault, and the report is the whole answer.
#[test]
fn verdict_none_with_a_missing_line_is_faults() {
    let answer = "TRIED:\n- run it twice => a.txt:1\n- stop in the middle => MISSING\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
    // The MISSING line is found wherever it is, not only in the list.
    let elsewhere =
        "TRIED:\n- run it twice => a.txt:1\nthe rest of the review\n- stop in the middle => MISSING\nFAULTS: none";
    assert_eq!(review_verdict(elsewhere), Ok(Some(elsewhere.to_string())));
}

/// An answer with no TRIED: list is not a verdict when its FAULTS line
/// is "FAULTS: none", and with a list and no FAULTS line the old error
/// stays. A count of 1 or more needs no list: see
/// verdict_a_count_needs_no_tried_list.
#[test]
fn verdict_none_needs_a_tried_list() {
    let err = review_verdict("the diff is clean\nFAULTS: none").unwrap_err();
    assert!(err.contains("TRIED"), "the reason is missing: {err}");
    // With a list, no FAULTS line stays the old error.
    let err = review_verdict("TRIED:\n- run it twice => a.txt:1").unwrap_err();
    assert!(err.contains("no FAULTS line"), "the reason is missing: {err}");
}

/// An empty TRIED: list is not a verdict either.
#[test]
fn verdict_empty_tried_list_is_an_error() {
    let err = review_verdict("TRIED:\nFAULTS: none").unwrap_err();
    assert!(err.contains("empty"), "the reason is missing: {err}");
    let err = review_verdict("TRIED:\n\nFAULTS: none").unwrap_err();
    assert!(err.contains("empty"), "the reason is missing: {err}");
    // Lines that are not "- " lines do not fill the list.
    let err = review_verdict("TRIED:\nnothing to list\nFAULTS: none").unwrap_err();
    assert!(err.contains("empty"), "the reason is missing: {err}");
}

/// A TRIED line vs a plain bullet: a bullet whose last sign leads what
/// happened — prose, a place, or MISSING — fills the list, and a bullet
/// with no sign does not, so a list of those is still empty.
#[test]
fn verdict_tried_line_vs_plain_bullet() {
    let answer = "TRIED:\n- run it twice => the second run breaks\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
    let err = review_verdict("TRIED:\n- one\nFAULTS: none").unwrap_err();
    assert!(err.contains("empty"), "the reason is missing: {err}");
}

/// An answer without a FAULTS line is an error, never a clean review.
#[test]
fn verdict_no_faults_line_is_an_error() {
    assert!(review_verdict("all clean").is_err());
    assert!(review_verdict("").is_err());
}

/// A 0, or words after the number, is an error — as today, before the
/// TRIED: list is even looked at.
#[test]
fn verdict_zero_and_words_after_the_number_are_errors() {
    assert!(review_verdict("FAULTS: 0").is_err());
    assert!(review_verdict("- x\nFAULTS: 2 extra words").is_err());
    let list = "TRIED:\n- run it twice => a.txt:1\n";
    assert!(review_verdict(&format!("{list}FAULTS: 0")).is_err());
    assert!(review_verdict(&format!("{list}FAULTS: 2 extra words")).is_err());
}

/// The heading in its other forms: with # before it, or with * or `
/// around it.
#[test]
fn verdict_heading_forms() {
    for heading in ["# TRIED:", "#TRIED:", "*TRIED:*", "`TRIED:`"] {
        let answer = format!("{heading}\n- run it twice => a.txt:1\nFAULTS: none");
        assert_eq!(review_verdict(&answer), Ok(None), "heading {heading}");
    }
}

/// The list in its other forms: a "* " bullet counts like a "- " one, and
/// an empty line does not end the list.
#[test]
fn verdict_list_forms() {
    let answer = "TRIED:\n\n- one => a.txt:1\n* two => b.txt:2\n\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// The MISSING tail in its other forms: * or ` around the word, or a full
/// stop after it.
#[test]
fn verdict_missing_forms() {
    for tail in ["=> *MISSING*", "=> `MISSING`", "=> MISSING."] {
        let answer = format!("TRIED:\n- stop in the middle {tail}\nFAULTS: none");
        assert_eq!(
            review_verdict(&answer),
            Ok(Some(answer.to_string())),
            "tail {tail}"
        );
    }
}

/// The last line in its other forms: * or ` around the whole line.
#[test]
fn verdict_last_line_forms() {
    for last in ["*FAULTS: none*", "`FAULTS: none`"] {
        let answer = format!("TRIED:\n- run it twice => a.txt:1\n{last}");
        assert_eq!(review_verdict(&answer), Ok(None), "last {last}");
    }
    for last in ["*FAULTS: 1*", "`FAULTS: 2`"] {
        let answer = format!("TRIED:\n- run it twice => a.txt:1\n{last}");
        assert_eq!(
            review_verdict(&answer),
            Ok(Some(answer.to_string())),
            "last {last}"
        );
    }
}

/// The forms together: a # heading, an empty line, a "* " bullet with a
/// *MISSING* tail and a `FAULTS: <number>` line.
#[test]
fn verdict_forms_together() {
    let answer = "# TRIED:\n\n* run it twice => *MISSING*\n`FAULTS: 1`";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
}

/// The heading wrapped in a full bold pair: **TRIED:** counts.
#[test]
fn verdict_double_mark_heading() {
    let answer = "**TRIED:**\n- run it twice => a.txt:1\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// The heading a level-2 mark with a full bold pair: ## **TRIED:**
/// counts.
#[test]
fn verdict_h2_double_mark_heading() {
    let answer = "## **TRIED:**\n- run it twice => a.txt:1\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// The bold around the word only, the colon outside: **TRIED**: counts.
#[test]
fn verdict_bold_heading_colon_outside() {
    let answer = "**TRIED**:\n- run it twice => a.txt:1\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// The MISSING tail in a full bold pair, with a full stop after it, or the
/// whole bullet wrapped: each is a MISSING thing, so the review has faults.
#[test]
fn verdict_double_mark_missing_forms() {
    for tail in ["- one => **MISSING**", "- one => **MISSING**.", "- **one => MISSING**"] {
        let answer = format!("TRIED:\n{tail}\nFAULTS: none");
        assert_eq!(
            review_verdict(&answer),
            Ok(Some(answer.to_string())),
            "tail {tail}"
        );
    }
}

/// The MISSING tail in a full bold pair with the full stop inside the bold
/// marks: **MISSING.** is a MISSING thing too, and a fault count line
/// keeps its handling.
#[test]
fn verdict_bold_missing_with_full_stop_inside() {
    let answer = "TRIED:\n- a => **MISSING.**\nFAULTS: none";
    assert_eq!(
        review_verdict(answer),
        Ok(Some(answer.to_string())),
        "the **MISSING.** tail is a fault"
    );
    let answer = "TRIED:\n- a => **MISSING.**\nFAULTS: 1";
    assert_eq!(
        review_verdict(answer),
        Ok(Some(answer.to_string())),
        "the FAULTS: 1 handling is unchanged"
    );
}

/// The word in the middle of the bullet is not a MISSING tail: the text
/// after the last "=>" must be the word alone, unwrapped, with at most a
/// trailing full stop.
#[test]
fn verdict_missing_word_in_prose_is_not_a_tail() {
    let answer =
        "TRIED:\n- run it twice => a.txt:1\n- note => MISSING in prose\n- note => not MISSING\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// The FAULTS line in a full bold pair, the marks only around the word, and
/// a bold count: each is read as its plain form.
#[test]
fn verdict_double_mark_faults_forms() {
    for last in ["**FAULTS: none**", "**FAULTS:** none"] {
        let answer = format!("TRIED:\n- run it twice => a.txt:1\n{last}");
        assert_eq!(review_verdict(&answer), Ok(None), "last {last}");
    }
    let answer = "TRIED:\n- run it twice => a.txt:1\n**FAULTS: 2**";
    assert_eq!(
        review_verdict(answer),
        Ok(Some(answer.to_string())),
        "last **FAULTS: 2**"
    );
}

/// The verdict is the last line that starts with FAULTS:, wherever it is,
/// and the lines after it are part of the report: today's answers that
/// listed the faults after the "FAULTS: 2" line.
#[test]
fn verdict_the_faults_line_wherever_it_is() {
    let answer = "The change does what the request asks.\n\
                  FAULTS: 2\n\
                  - a.txt:1: the fault\n\
                  - b.txt:2: the other fault";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
}

/// "FAULTS: <number>" of 1 or more needs no TRIED list: a fault is never
/// thrown away for its form, whatever the answer holds before the line.
#[test]
fn verdict_a_count_needs_no_tried_list() {
    let answer = "- a.txt:1: the fault\nFAULTS: 1";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
    let answer = "nothing else at all\nFAULTS: 3";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
}

/// "FAULTS: none" stays strict: the items of the TRIED list may use "=>",
/// "->", an em dash or ": " before what happened, and any item ending in
/// MISSING is a fault, with any of those signs.
#[test]
fn verdict_none_takes_the_four_signs() {
    let answer = "TRIED:\n- one => a.txt:1\n- two -> b.txt:2\n- three — c.txt:3\n- four: d.txt:4\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
    for sign in ["=>", "->", "—", ": "] {
        let answer = format!("TRIED:\n- one {sign} a.txt:1\n- two {sign} MISSING\nFAULTS: none");
        assert_eq!(
            review_verdict(&answer),
            Ok(Some(answer.to_string())),
            "sign {sign}"
        );
    }
}

/// No FAULTS line, and a count of 0, are not a verdict — whatever the
/// rest of the answer holds.
#[test]
fn verdict_no_line_or_zero_is_not_a_verdict() {
    let err = review_verdict("all clean\n- a.txt:1: the fault").unwrap_err();
    assert!(err.contains("no FAULTS line"), "the reason is missing: {err}");
    let err = review_verdict("TRIED:\n- run it twice => a.txt:1\nFAULTS: 0").unwrap_err();
    assert!(err.contains("FAULTS: 0"), "the reason is missing: {err}");
}

/// The second question does not start the review again: it holds the
/// answer, what is wrong with it, and the ask to rewrite that answer in
/// the right TRIED form, without opening files or running commands.
#[test]
fn the_second_question_asks_only_the_rewrite() {
    let answer = "all clean, with no FAULTS line";
    let prompt = review_rewrite_prompt(answer, "the answer has no FAULTS line");
    assert!(prompt.contains(answer));
    assert!(prompt.contains("the answer has no FAULTS line"));
    assert!(prompt.contains("Rewrite that answer in the right TRIED form"));
    assert!(prompt.contains("do not open a file"));
    assert!(prompt.contains("do not run a command"));
    // The review is not started again: no diff path and no list rule.
    assert!(!prompt.contains("diff"));
    assert!(!prompt.contains("REQUESTED"));
}