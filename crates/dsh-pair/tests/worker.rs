//! The worker's prompts and verdict parser, pure: no agent, no model.

use dsh_pair::plan::Plan;
use dsh_pair::worker::{fix_prompt, review_prompt, review_verdict, write_prompt};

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
    assert!(prompt.contains("Run the tests of what you touch."));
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

/// The review prompt holds the brief, the path of the diff and the FAULTS
/// rule, in the order the corrections ask for.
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
        .find("Change no file and commit nothing")
        .expect("the no-change rule");
    let path = prompt.find("/tmp/review-0.diff").expect("the path");
    let request = prompt.find("<request>").expect("the tags");
    let fault = prompt.find("A fault is").expect("the fault");
    let rule = prompt.find("FAULTS: none").expect("the rule");
    assert!(change < quiet && quiet < path && path < request && request < fault && fault < rule);
}

/// An answer ending in "FAULTS: none" is clean.
#[test]
fn verdict_none() {
    assert_eq!(review_verdict("the diff is clean\nFAULTS: none"), Ok(None));
}

/// An answer ending in "FAULTS: <number>" keeps the whole answer as the
/// report, even with empty lines after it.
#[test]
fn verdict_faults() {
    let answer = "- a.txt:1: the fault\nFAULTS: 1";
    assert_eq!(review_verdict(answer), Ok(Some(answer.to_string())));
    let trailing = "- a.txt:1: the fault\nFAULTS: 1\n\n";
    assert_eq!(review_verdict(trailing), Ok(Some(trailing.to_string())));
}

/// An answer without a FAULTS line is an error, never a clean review.
#[test]
fn verdict_no_faults_line_is_an_error() {
    assert!(review_verdict("all clean").is_err());
    assert!(review_verdict("").is_err());
}

/// A 0, or words after the number, is an error.
#[test]
fn verdict_zero_and_words_after_the_number_are_errors() {
    assert!(review_verdict("FAULTS: 0").is_err());
    assert!(review_verdict("- x\nFAULTS: 2 extra words").is_err());
}