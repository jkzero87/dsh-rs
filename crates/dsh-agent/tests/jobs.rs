//! The background commands' tools array: with the flag off the request's
//! tools array stays the `tools.json` asset byte for byte — the recorded
//! fixtures keep passing — and with the flag on the three job tools ride
//! between `grep` and `read` in dsh's alphabetical order, byte for byte.
//!
//! The registry itself is exercised by the unit tests in `src/jobs.rs`
//! (fake process) and by the live tool tests in `tests/local_tools.rs`.

use serde_json::Value;

use dsh_agent::conversation::Conversation;
use dsh_agent::jobs::JOB_TOOLS_JSON;
use dsh_agent::{Message, RequestHead};

fn head() -> RequestHead {
    RequestHead {
        model: "test-model".to_string(),
        max_completion_tokens: 1000,
        reasoning_effort: "medium".to_string(),
    }
}

/// The tools array of one request, sliced out of the request text the way
/// the wire carries it.
fn tools_array(background_jobs: bool, todo: bool) -> String {
    let mut conversation = Conversation::new_with_exe(&head(), None, None, todo, background_jobs);
    conversation.push(&Message::User("hello".into()));
    let request = conversation.request().to_string();
    let marker = ",\"tools\":";
    let start = request.find(marker).expect("tools marker") + marker.len();
    let end = request[start..]
        .find(",\"reasoning_effort\":")
        .map(|i| start + i)
        .expect("effort marker");
    request[start..end].to_string()
}

#[test]
fn without_the_flag_the_tools_array_is_the_asset_byte_for_byte() {
    // The gate off: every request stays exactly as it was before the piece,
    // so the recorded fixtures pass unchanged. (The byte identity is the
    // proof: the asset's own `bash` description mentions the job tools, so a
    // substring check would not tell an insertion from the description.)
    let tools = tools_array(false, false);
    assert_eq!(tools, include_str!("../src/assets/tools.json"));
    // And no tool of the array is a job tool.
    let body: Value = serde_json::from_str(&format!(r#"{{"tools":{tools}}}"#))
        .expect("request JSON");
    let names: Vec<&str> = body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["function"]["name"].as_str().expect("name"))
        .collect();
    assert!(!names.contains(&"job_output"));
    assert!(!names.contains(&"job_kill"));
    assert!(!names.contains(&"job_list"));
    // The flag does not move the task list either.
    let tools = tools_array(false, true);
    assert_eq!(
        tools.matches("{\"type\":\"function\"").count(),
        include_str!("../src/assets/tools.json")
            .matches("{\"type\":\"function\"")
            .count()
            + 1,
        "only the task list tool joined"
    );
}

#[test]
fn with_the_flag_the_job_tools_ride_between_grep_and_read() {
    let tools = tools_array(true, false);
    // The three definitions ride verbatim: raw JSON, never re-serialized.
    assert!(tools.contains(JOB_TOOLS_JSON), "the job tools are in");
    // And they parse to dsh's tools array, in the alphabetical slot: the
    // job tools sit between `grep` and `read`.
    let body: Value = serde_json::from_str(&format!(r#"{{"tools":{tools}}}"#))
        .expect("request JSON");
    let names: Vec<&str> = body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["function"]["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        names,
        [
            "bash",
            "edit",
            "glob",
            "grep",
            "job_kill",
            "job_list",
            "job_output",
            "read",
            "read_image",
            "write",
        ]
    );
    // `job_output` carries dsh's schema: `job_id` required, `wait` a boolean,
    // `timeout_ms` a number.
    let job_output = body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["function"]["name"] == "job_output")
        .expect("job_output");
    assert_eq!(job_output["type"], "function");
    let parameters = &job_output["function"]["parameters"];
    assert_eq!(parameters["required"][0], "job_id");
    assert_eq!(parameters["properties"]["job_id"]["type"], "string");
    assert_eq!(parameters["properties"]["wait"]["type"], "boolean");
    assert_eq!(parameters["properties"]["timeout_ms"]["type"], "number");
    // `job_kill` takes an optional reason; `job_list` takes nothing.
    let job_kill = body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["function"]["name"] == "job_kill")
        .expect("job_kill");
    assert_eq!(
        job_kill["function"]["parameters"]["required"][0], "job_id"
    );
    assert_eq!(
        job_kill["function"]["parameters"]["properties"]["reason"]["type"], "string"
    );
    let job_list = body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["function"]["name"] == "job_list")
        .expect("job_list");
    assert_eq!(
        job_list["function"]["parameters"]["properties"]
            .as_object()
            .expect("properties")
            .len(),
        0
    );
}

#[test]
fn both_flags_keep_every_tool() {
    let tools = tools_array(true, true);
    assert!(tools.contains(JOB_TOOLS_JSON));
    let body: Value = serde_json::from_str(&format!(r#"{{"tools":{tools}}}"#))
        .expect("request JSON");
    let names: Vec<&str> = body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["function"]["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names.len(), 11);
    assert!(names.contains(&"todo_write"));
    assert!(names.contains(&"job_output"));
}