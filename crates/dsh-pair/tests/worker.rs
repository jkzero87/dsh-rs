//! The worker's prompts and verdict parser, pure: no agent, no model.

use dsh_pair::plan::Plan;
use dsh_pair::worker::{fix_prompt, review_prompt, review_rewrite_prompt, review_verdict, write_prompt};

/// A small valid plan, for its brief.
fn plan() -> Plan {
    Plan::parse(
        r#"{"goal": "ship", "tasks": [{"title": "one", "request": "r", "files": ["a.txt"], "minutes": 1, "review": false}]}"#,
    )
    .unwrap()
}

/// The write prompt holds the brief and the three rules of the house.
#[test]
fn write_prompt_has_the_brief_and_the_house_rules() {
    let brief = plan().brief(0);
    let prompt = write_prompt(&brief);
    assert!(prompt.contains(&brief));
    assert!(prompt.contains("Run the tests of what you touch, unless your task says not to run them."));
    assert!(prompt.contains("Commit your work."));
    assert!(prompt.contains("Do not push."));
}

/// The fix prompt holds the write prompt and the report.
#[test]
fn fix_prompt_has_the_report() {
    let prompt = fix_prompt("the brief", "the review found a fault");
    assert!(prompt.contains("the brief"));
    assert!(prompt.contains("the review found a fault"));
    assert!(prompt.contains(&write_prompt("the brief")));
}

/// The review prompt holds the brief, the path of the diff, the REQUESTED
/// list rule and the FAULTS rule, in the order the corrections ask for.
#[test]
fn review_prompt_has_the_brief_the_path_and_the_rule() {
    let brief = plan().brief(0);
    let prompt = review_prompt(&brief, "/tmp/review-0.diff");
    assert!(prompt.contains(&brief));
    assert!(prompt.contains("/tmp/review-0.diff"));
    assert!(prompt.contains("Do not run tests whose code is still empty in this folder: read them and check only that they compile, with --no-run"));
    assert!(prompt.contains("FAULTS: none"));
    assert!(prompt.contains("FAULTS: <number>"));
    let change = prompt.find("just made a change").expect("the change");
    let quiet = prompt
        .find("Change no file and commit nothing")
        .expect("the no-change rule");
    let path = prompt.find("/tmp/review-0.diff").expect("the path");
    let request = prompt.find("<request>").expect("the tags");
    let list = prompt.find("REQUESTED:").expect("the REQUESTED rule");
    let fault = prompt.find("A fault is").expect("the fault");
    let rule = prompt.find("FAULTS: none").expect("the rule");
    assert!(change < quiet && quiet < path && path < request && request < list && list < fault && fault < rule);
}

/// The review prompt asks for the list before anything else, one thing per
/// line under REQUESTED:, with the two line forms and the MISSING fault.
#[test]
fn review_prompt_asks_the_requested_list_before_anything_else() {
    let prompt = review_prompt("the brief", "/tmp/review-0.diff");
    assert!(prompt.contains("Before anything else"));
    assert!(prompt.contains("under the line REQUESTED:"));
    assert!(prompt.contains("- <the thing> => <file>:<line>"));
    assert!(prompt.contains("- <the thing> => MISSING"));
    assert!(prompt.contains("A thing that is MISSING is a fault"));
    assert!(prompt.contains("counted in the FAULTS line"));
}

/// The review prompt says an example written in the request is a thing
/// requested too, wherever it is in the text.
#[test]
fn review_prompt_says_examples_are_requested() {
    let prompt = review_prompt("the brief", "/tmp/review-0.diff");
    assert!(prompt.contains("An example written in the request is a thing requested too"));
    assert!(prompt.contains("wherever it is in the text"));
}

/// A clean answer: a full REQUESTED: list and "FAULTS: none", nothing
/// MISSING, is clean.
#[test]
fn verdict_none() {
    let answer = "REQUESTED:\n- one => a.txt:1\n- two => b.txt:2\nthe diff is clean\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// An answer ending in "FAULTS: <number>" keeps the whole answer as the
/// report, even with empty lines after it, when its REQUESTED: list is
/// there.
#[test]
fn verdict_faults() {
    let answer = "REQUESTED:\n- one => MISSING\n- a.txt:1: the fault\nFAULTS: 1";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
    let trailing = "REQUESTED:\n- one => MISSING\n- a.txt:1: the fault\nFAULTS: 1\n\n";
    assert_eq!(review_verdict(trailing), Ok(Some(trailing.to_string())));
}

/// "FAULTS: none" with a line ending in "=> MISSING" is a review with
/// faults: a MISSING thing is a fault, and the report is the whole answer.
#[test]
fn verdict_none_with_a_missing_line_is_faults() {
    let answer = "REQUESTED:\n- one => a.txt:1\n- two => MISSING\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
    // The MISSING line is found wherever it is, not only in the list.
    let elsewhere =
        "REQUESTED:\n- one => a.txt:1\nthe rest of the review\n- two => MISSING\nFAULTS: none";
    assert_eq!(review_verdict(elsewhere), Ok(Some(elsewhere.to_string())));
}

/// An answer with no REQUESTED: list is not a verdict when its FAULTS
/// line is "FAULTS: none", and with a list and no FAULTS line the old
/// error stays. A count of 1 or more needs no list: see
/// verdict_a_count_needs_no_requested_list.
#[test]
fn verdict_none_needs_a_requested_list() {
    let err = review_verdict("the diff is clean\nFAULTS: none").unwrap_err();
    assert!(err.contains("REQUESTED"), "the reason is missing: {err}");
    // With a list, no FAULTS line stays the old error.
    let err = review_verdict("REQUESTED:\n- one => a.txt:1").unwrap_err();
    assert!(err.contains("no FAULTS line"), "the reason is missing: {err}");
}

/// An empty REQUESTED: list is not a verdict either.
#[test]
fn verdict_empty_requested_list_is_an_error() {
    let err = review_verdict("REQUESTED:\nFAULTS: none").unwrap_err();
    assert!(err.contains("empty"), "the reason is missing: {err}");
    let err = review_verdict("REQUESTED:\n\nFAULTS: none").unwrap_err();
    assert!(err.contains("empty"), "the reason is missing: {err}");
    // Lines that are not "- " lines do not fill the list.
    let err = review_verdict("REQUESTED:\nnothing to list\nFAULTS: none").unwrap_err();
    assert!(err.contains("empty"), "the reason is missing: {err}");
}

/// An answer without a FAULTS line is an error, never a clean review.
#[test]
fn verdict_no_faults_line_is_an_error() {
    assert!(review_verdict("all clean").is_err());
    assert!(review_verdict("").is_err());
}

/// A 0, or words after the number, is an error — as today, before the
/// REQUESTED: list is even looked at.
#[test]
fn verdict_zero_and_words_after_the_number_are_errors() {
    assert!(review_verdict("FAULTS: 0").is_err());
    assert!(review_verdict("- x\nFAULTS: 2 extra words").is_err());
    let list = "REQUESTED:\n- one => a.txt:1\n";
    assert!(review_verdict(&format!("{list}FAULTS: 0")).is_err());
    assert!(review_verdict(&format!("{list}FAULTS: 2 extra words")).is_err());
}

/// The heading in its other forms: with # before it, or with * or `
/// around it.
#[test]
fn verdict_heading_forms() {
    for heading in ["# REQUESTED:", "#REQUESTED:", "*REQUESTED:*", "`REQUESTED:`"] {
        let answer = format!("{heading}\n- one => a.txt:1\nFAULTS: none");
        assert_eq!(review_verdict(&answer), Ok(None), "heading {heading}");
    }
}

/// The list in its other forms: a "* " bullet counts like a "- " one, and
/// an empty line does not end the list.
#[test]
fn verdict_list_forms() {
    let answer = "REQUESTED:\n\n- one => a.txt:1\n* two => b.txt:2\n\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
    // A bullet whose sign leads prose is a fault, not a thing requested:
    // a list with only those is still empty.
    let err =
        review_verdict("REQUESTED:\n* a.txt:1: the fault\n- one\nFAULTS: none").unwrap_err();
    assert!(err.contains("empty"), "the reason is missing: {err}");
}

/// The MISSING tail in its other forms: * or ` around the word, or a full
/// stop after it.
#[test]
fn verdict_missing_forms() {
    for tail in ["=> *MISSING*", "=> `MISSING`", "=> MISSING."] {
        let answer = format!("REQUESTED:\n- one {tail}\nFAULTS: none");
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
        let answer = format!("REQUESTED:\n- one => a.txt:1\n{last}");
        assert_eq!(review_verdict(&answer), Ok(None), "last {last}");
    }
    for last in ["*FAULTS: 1*", "`FAULTS: 2`"] {
        let answer = format!("REQUESTED:\n- one => a.txt:1\n{last}");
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
    let answer = "# REQUESTED:\n\n* one => *MISSING*\n`FAULTS: 1`";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
}

/// The heading wrapped in a full bold pair: **REQUESTED:** counts.
#[test]
fn verdict_double_mark_heading() {
    let answer = "**REQUESTED:**\n- one => a.txt:1\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// The heading a level-2 mark with a full bold pair: ## **REQUESTED:**
/// counts.
#[test]
fn verdict_h2_double_mark_heading() {
    let answer = "## **REQUESTED:**\n- one => a.txt:1\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// The bold around the word only, the colon outside: **REQUESTED**: counts.
#[test]
fn verdict_bold_heading_colon_outside() {
    let answer = "**REQUESTED**:\n- one => a.txt:1\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// The MISSING tail in a full bold pair, with a full stop after it, or the
/// whole bullet wrapped: each is a MISSING thing, so the review has faults.
#[test]
fn verdict_double_mark_missing_forms() {
    for tail in ["- one => **MISSING**", "- one => **MISSING**.", "- **one => MISSING**"] {
        let answer = format!("REQUESTED:\n{tail}\nFAULTS: none");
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
    let answer = "REQUESTED:\n- a => **MISSING.**\nFAULTS: none";
    assert_eq!(
        review_verdict(answer),
        Ok(Some(answer.to_string())),
        "the **MISSING.** tail is a fault"
    );
    let answer = "REQUESTED:\n- a => **MISSING.**\nFAULTS: 1";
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
        "REQUESTED:\n- one => a.txt:1\n- note => MISSING in prose\n- note => not MISSING\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
}

/// The FAULTS line in a full bold pair, the marks only around the word, and
/// a bold count: each is read as its plain form.
#[test]
fn verdict_double_mark_faults_forms() {
    for last in ["**FAULTS: none**", "**FAULTS:** none"] {
        let answer = format!("REQUESTED:\n- one => a.txt:1\n{last}");
        assert_eq!(review_verdict(&answer), Ok(None), "last {last}");
    }
    let answer = "REQUESTED:\n- one => a.txt:1\n**FAULTS: 2**";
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

/// "FAULTS: <number>" of 1 or more needs no REQUESTED list: a fault is
/// never thrown away for its form, whatever the answer holds before the
/// line.
#[test]
fn verdict_a_count_needs_no_requested_list() {
    let answer = "- a.txt:1: the fault\nFAULTS: 1";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
    let answer = "nothing else at all\nFAULTS: 3";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
}

/// "FAULTS: none" stays strict: the items of the REQUESTED list may use
/// "=>", "->", an em dash or ": " before the file and line, and any item
/// ending in MISSING is a fault, with any of those signs.
#[test]
fn verdict_none_takes_the_four_signs() {
    let answer = "REQUESTED:\n- one => a.txt:1\n- two -> b.txt:2\n- three — c.txt:3\n- four: d.txt:4\nFAULTS: none";
    assert_eq!(review_verdict(answer), Ok(None));
    for sign in ["=>", "->", "—", ": "] {
        let answer = format!("REQUESTED:\n- one {sign} a.txt:1\n- two {sign} MISSING\nFAULTS: none");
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
    let err = review_verdict("REQUESTED:\n- one => a.txt:1\nFAULTS: 0").unwrap_err();
    assert!(err.contains("FAULTS: 0"), "the reason is missing: {err}");
}

/// The second question does not start the review again: it holds the
/// answer, what is wrong with it, and the ask to rewrite that answer in
/// the right form, without opening files or running commands.
#[test]
fn the_second_question_asks_only_the_rewrite() {
    let answer = "all clean, with no FAULTS line";
    let prompt = review_rewrite_prompt(answer, "the answer has no FAULTS line");
    assert!(prompt.contains(answer));
    assert!(prompt.contains("the answer has no FAULTS line"));
    assert!(prompt.contains("Rewrite that answer in the right form"));
    assert!(prompt.contains("do not open a file"));
    assert!(prompt.contains("do not run a command"));
    // The review is not started again: no diff path and no list rule.
    assert!(!prompt.contains("diff"));
    assert!(!prompt.contains("REQUESTED"));
}