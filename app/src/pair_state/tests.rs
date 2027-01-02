//! Tests for pair_state: the two-agent pair chat line builder.
use super::*;
use crate::state::{AppMsg, ApprovalStatus, ChatState, ItemKind, TodoStatus};
use serde_json::json;
use std::time::Duration;

fn env(time: u64, ty: &str, data: Value) -> Value {
    json!({ "type": ty, "seq": 1, "time": time, "data": data })
}

fn inner_env(ty: &str, data: Value) -> Value {
    json!({ "type": ty, "seq": 1, "time": 1000, "data": data })
}

fn pair_event(time: u64, agent: &str, task: Option<usize>, inner: Value) -> Value {
    let task = match task {
        Some(task) => json!(task),
        None => Value::Null,
    };
    env(
        time,
        "pair/event",
        json!({
            "method": "session.event",
            "params": { "sessionId": "dsh-pair", "event": inner },
            "agent": agent,
            "task": task,
        }),
    )
}

fn pair_step(time: u64, agent: &str, task: usize, title: &str, word: &str, started: bool) -> Value {
    env(
        time,
        "pair/step",
        json!({
            "agent": agent, "task": task, "title": title, "step": word, "started": started,
        }),
    )
}

fn assistant(text: &str, input: u64, output: u64, cached: u64) -> Value {
    inner_env(
        "assistant/message",
        json!({
            "message": { "content": [{ "type": "text", "text": text }] },
            "usage": { "inputTokens": input, "outputTokens": output, "cacheReadTokens": cached },
        }),
    )
}

fn tool_call(call_id: &str, name: &str, step: u64) -> Value {
    inner_env(
        "tool/call",
        json!({ "turn": 1, "step": step, "callId": call_id, "name": name, "arguments": {} }),
    )
}

fn summary(state: &ChatState) -> Vec<(ItemKind, String)> {
    state
        .items
        .iter()
        .map(|item| (item.kind, item.text.clone()))
        .collect()
}

fn agent_summaries(state: &ChatState) -> Vec<(String, String, String, Option<usize>, bool)> {
    state
        .items
        .iter()
        .enumerate()
        .filter_map(|(index, _item)| {
            state.agent_step(index).map(|step| {
                (
                    step.agent.clone(),
                    step.word.clone(),
                    step.title.clone(),
                    step.task,
                    step.running,
                )
            })
        })
        .collect()
}

#[test]
fn two_agents_at_once_keep_their_own_rows() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
    // Same call id and step number in both agents, mixed.
    st.apply(AppMsg::Event(pair_event(
        400,
        "A",
        Some(0),
        inner_env("step/start", json!({ "step": 1 })),
    )));
    st.apply(AppMsg::Event(pair_event(
        500,
        "B",
        Some(1),
        inner_env("step/start", json!({ "step": 1 })),
    )));
    st.apply(AppMsg::Event(pair_event(600, "A", Some(0), tool_call("c1", "read", 1))));
    st.apply(AppMsg::Event(pair_event(700, "B", Some(1), tool_call("c1", "bash", 1))));
    st.apply(AppMsg::Event(pair_event(800, "A", Some(0), assistant("A text", 10, 20, 5))));
    st.apply(AppMsg::Event(pair_event(900, "B", Some(1), assistant("B text", 30, 40, 7))));

    assert_eq!(
        agent_summaries(&st),
        vec![
            ("A".into(), "write".into(), "one".into(), Some(0), true),
            ("B".into(), "write".into(), "two".into(), Some(1), true),
        ]
    );
    let a = st.agent_step(0).unwrap();
    assert_eq!(
        summary(&a.inner),
        vec![
            (ItemKind::ToolCall, String::new()),
            (ItemKind::AssistantText, "A text".into()),
        ]
    );
    assert_eq!(a.inner.items[0].tool.as_ref().unwrap().name, "read");
    let b = st.agent_step(1).unwrap();
    assert_eq!(
        summary(&b.inner),
        vec![
            (ItemKind::ToolCall, String::new()),
            (ItemKind::AssistantText, "B text".into()),
        ]
    );
    assert_eq!(b.inner.items[0].tool.as_ref().unwrap().name, "bash");
    // Each inner usage counted in the main totals exactly once.
    assert_eq!(st.tokens_read, 40);
    assert_eq!(st.tokens_written, 60);
    assert_eq!(st.tokens_cached, 12);
    assert_eq!(
        st.open_agent_context_tokens(),
        vec![
            ("A".to_string(), Some(35), None),
            ("B".to_string(), Some(77), None),
        ]
    );
}

#[test]
fn planner_plan_and_one_task_run_through_join() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_event(
        200,
        "B",
        None,
        inner_env(
            "user/message",
            json!({ "content": [{ "type": "text", "text": "plan it" }] }),
        ),
    )));
    st.apply(AppMsg::Event(pair_event(
        300,
        "B",
        None,
        assistant("planning done", 1, 2, 0),
    )));
    assert_eq!(st.items.len(), 1);
    assert_eq!(st.items[0].kind, ItemKind::AgentStep);
    assert_eq!(st.agent_step(0).unwrap().word, "plan");
    assert_eq!(st.agent_step(0).unwrap().inner.items.len(), 1);
    st.apply(AppMsg::Event(env(
        400,
        "pair/plan",
        json!({ "goal": "ship", "tasks": [{ "title": "one" }], "agent": "", "task": null }),
    )));
    assert!(!st.agent_step(0).unwrap().running);
    assert_eq!(st.agent_step(0).unwrap().end, Some(400));
    assert_eq!(
        st.todos.as_ref().unwrap()[0].status,
        TodoStatus::Pending
    );
    for (time, agent, word, started) in [
        (500, "A", "write", true),
        (600, "A", "write", false),
        (700, "B", "review", true),
        (800, "B", "review", false),
        (900, "A", "fix", true),
        (1000, "A", "fix", false),
        (1100, "B", "join", true),
        (1200, "B", "join", false),
    ] {
        st.apply(AppMsg::Event(pair_step(time, agent, 0, "one", word, started)));
        if started {
            assert_eq!(
                st.todos.as_ref().unwrap()[0].status,
                TodoStatus::InProgress
            );
        }
    }
    assert_eq!(
        agent_summaries(&st),
        vec![
            ("B".into(), "plan".into(), "Planning".into(), None, false),
            ("A".into(), "write".into(), "one".into(), Some(0), false),
            ("B".into(), "review".into(), "one".into(), Some(0), false),
            ("A".into(), "fix".into(), "one".into(), Some(0), false),
            ("B".into(), "join".into(), "one".into(), Some(0), false),
        ]
    );
    assert_eq!(st.todos.as_ref().unwrap()[0].status, TodoStatus::Completed);
}

#[test]
fn planner_with_no_plan_leaves_a_plan_step_and_final_message() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_event(
        200,
        "B",
        None,
        assistant("just an answer", 1, 1, 0),
    )));
    st.apply(AppMsg::Event(env(
        300,
        "assistant/message",
        json!({ "message": { "content": [{ "type": "text", "text": "just an answer" }] } }),
    )));
    st.apply(AppMsg::Event(env(
        400,
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    )));
    assert_eq!(
        summary(&st),
        vec![
            (ItemKind::AgentStep, "Planning".into()),
            (ItemKind::AssistantText, "just an answer".into()),
        ]
    );
    assert!(!st.agent_step(0).unwrap().running);
    assert_eq!(st.todos, None);
}

#[test]
fn turn_end_closes_an_open_step() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(env(
        300,
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    )));
    let step = st.agent_step(0).unwrap();
    assert!(!step.running);
    assert_eq!(step.start, Some(200));
    assert_eq!(step.end, Some(300));
    assert!(st.pair_open.is_empty());
}

#[test]
fn ended_rows_read_done_the_frozen_sum_and_the_last_average() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A writes task 0 (200-700) then fixes it (800-1100); B reviews
    // task 0 (300-1000) then joins it (1200-1400) — the join does
    // not count in the sum.
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 0, "one", "review", true)));
    // A's step carries a context and a rate sample: 1000 tokens over
    // 5 s — the average 200. B's events carry no rate.
    let parts = ContextParts {
        files: 300,
        thinking: 100,
        actions: 50,
        yours: 30,
        notes: 0,
        rules: 20,
        compact_at: 900,
        window: 1000,
    };
    {
        let a = st.agent_step_mut(0).unwrap();
        a.inner.context_parts = Some(parts);
        a.inner.context_tokens = Some(500);
        a.inner.note_rate(1000, Duration::from_secs(5));
    }
    // The dock draws while the steps run: the clocks and the memory
    // fill (A's bar from its step; B has none to remember).
    let rows = open_pair_rows(&mut st, Instant::now(), 0);
    assert_eq!(rows.len(), 2);
    // The steps end: A's write 700, A's fix 800-1100, B's review
    // 1000, B's join 1200-1400.
    st.apply(AppMsg::Event(pair_step(700, "A", 0, "one", "write", false)));
    st.apply(AppMsg::Event(pair_step(800, "A", 0, "one", "fix", true)));
    st.apply(AppMsg::Event(pair_step(1000, "B", 0, "one", "review", false)));
    st.apply(AppMsg::Event(pair_step(1100, "A", 0, "one", "fix", false)));
    st.apply(AppMsg::Event(pair_step(1200, "B", 0, "one", "join", true)));
    st.apply(AppMsg::Event(pair_step(1400, "B", 0, "one", "join", false)));
    // The turn ends: the clocks clear, the memory stays.
    st.apply(AppMsg::Event(env(
        1500,
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    )));
    assert!(st.pair_now_clocks.is_empty());
    assert!(!st.pair_context_memory.is_empty());
    // The gate holds after the end, and the next turn closes it.
    assert!(pair_dock_shown(&st));
    // The ended rows: "done", the frozen sum of the write/review/fix
    // durations, the last average kept, cache and steps a dash. The
    // dock reads them only between the end and the next turn's
    // start — while the turn is not running.
    let rows = ended_pair_rows(&st);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].agent, "A");
    assert_eq!(rows[0].now_word, "done");
    // A: write 500 ms + fix 300 ms; the average 200; the memory's
    // bar and its percent (500 of 1000).
    assert_eq!(rows[0].now_elapsed, Duration::from_millis(800));
    assert_eq!(rows[0].avg, Some(200));
    assert_eq!(rows[0].parts, Some(parts));
    assert_eq!(rows[0].percent, Some(50));
    assert_eq!(rows[0].cache, None);
    assert_eq!(rows[0].steps, None);
    // B: review 700 ms — the join's 200 ms do not count; the events
    // carry no rate and no context: average, bar and percent a dash.
    assert_eq!(rows[1].agent, "B");
    assert_eq!(rows[1].now_word, "done");
    assert_eq!(rows[1].now_elapsed, Duration::from_millis(700));
    assert_eq!(rows[1].avg, None);
    assert_eq!(rows[1].parts, None);
    assert_eq!(rows[1].percent, None);
    assert_eq!(rows[1].cache, None);
    assert_eq!(rows[1].steps, None);
    st.apply(AppMsg::Event(env(1600, "turn/start", json!({ "turn": 2 }))));
    assert!(!pair_dock_shown(&st));
}

#[test]
fn the_second_two_agent_turn_shows_only_its_own_time_and_average() {
    let mut st = ChatState::new("/work");
    // ---- Turn 1 ----
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A writes task 0 (200-700), B reviews it (300-1000), A fixes it
    // (800-1100).
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 0, "one", "review", true)));
    // A's step carries a context and a rate sample: 1000 tokens over
    // 5 s — the average 200.
    let parts1 = ContextParts {
        files: 300,
        thinking: 100,
        actions: 50,
        yours: 30,
        notes: 0,
        rules: 20,
        compact_at: 900,
        window: 1000,
    };
    {
        let a = st.agent_step_mut(0).unwrap();
        a.inner.context_parts = Some(parts1);
        a.inner.context_tokens = Some(500);
        a.inner.note_rate(1000, Duration::from_secs(5));
    }
    assert_eq!(agent_avg_rate(&st, "A"), Some(200));
    st.apply(AppMsg::Event(pair_step(700, "A", 0, "one", "write", false)));
    st.apply(AppMsg::Event(pair_step(800, "A", 0, "one", "fix", true)));
    st.apply(AppMsg::Event(pair_step(1000, "B", 0, "one", "review", false)));
    st.apply(AppMsg::Event(pair_step(1100, "A", 0, "one", "fix", false)));
    st.apply(AppMsg::Event(env(
        1200,
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    )));
    // After turn 1: the frozen sum of its own steps — A write 500 +
    // fix 300 = 800; the average 200; B's review 700.
    let rows = ended_pair_rows(&st);
    assert_eq!(rows[0].now_elapsed, Duration::from_millis(800));
    assert_eq!(rows[0].avg, Some(200));
    assert_eq!(rows[1].now_elapsed, Duration::from_millis(700));
    // ---- Turn 2 ----
    st.apply(AppMsg::Event(env(1300, "turn/start", json!({ "turn": 2 }))));
    // The new turn starts with empty bars: nothing remembered from
    // turn 1.
    assert!(st.pair_context_memory.is_empty());
    // A writes task 0 again (1400-2100), B reviews it (1500-2400),
    // A fixes it (2200-2700). Turn 1's steps stay in the chat but
    // leave the sums.
    st.apply(AppMsg::Event(pair_step(1400, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(1500, "B", 0, "one", "review", true)));
    // A's new step (item 3) carries no context yet and a rate sample
    // of its own: 2000 tokens over 4 s — the average 500, and only
    // turn 2's step joins it: no parts or percent from turn 1.
    st.agent_step_mut(3).unwrap().inner.note_rate(2000, Duration::from_secs(4));
    let rows = open_pair_rows(&mut st, Instant::now(), 0);
    assert_eq!(rows.len(), 2);
    assert_eq!(agent_avg_rate(&st, "A"), Some(500));
    assert_eq!(rows[0].avg, Some(500));
    assert_eq!(rows[0].parts, None);
    assert_eq!(rows[0].percent, None);
    // A's step carries its own context: its own bar and percent.
    let parts2 = ContextParts {
        files: 100,
        thinking: 50,
        actions: 50,
        yours: 50,
        notes: 0,
        rules: 0,
        compact_at: 900,
        window: 1000,
    };
    {
        let a = st.agent_step_mut(3).unwrap();
        a.inner.context_parts = Some(parts2);
        a.inner.context_tokens = Some(400);
    }
    let rows = open_pair_rows(&mut st, Instant::now(), 0);
    assert_eq!(rows[0].parts, Some(parts2));
    assert_eq!(rows[0].percent, Some(40));
    st.apply(AppMsg::Event(pair_step(2100, "A", 0, "one", "write", false)));
    st.apply(AppMsg::Event(pair_step(2200, "A", 0, "one", "fix", true)));
    st.apply(AppMsg::Event(pair_step(2400, "B", 0, "one", "review", false)));
    st.apply(AppMsg::Event(pair_step(2700, "A", 0, "one", "fix", false)));
    st.apply(AppMsg::Event(env(
        2800,
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    )));
    // After turn 2: the frozen sum of turn 2's own steps only —
    // A write 700 + fix 500 = 1200, not turn 1's 800; the average
    // 500, not turn 1's 200; B's review 900 and no rate.
    let rows = ended_pair_rows(&st);
    assert_eq!(rows[0].now_elapsed, Duration::from_millis(1200));
    assert_eq!(rows[0].avg, Some(500));
    assert_eq!(rows[1].now_elapsed, Duration::from_millis(900));
    assert_eq!(rows[1].avg, None);
}

#[test]
fn a_turn_whose_dock_never_drew_leaves_nothing_after_the_end() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A one-agent turn: no pair step ever — the clocks and the
    // memory stay empty, so the end leaves nothing and the gate
    // never opens.
    st.apply(AppMsg::Event(env(
        200,
        "assistant/message",
        json!({ "message": { "content": [{ "type": "text", "text": "one" }] } }),
    )));
    st.apply(AppMsg::Event(env(
        300,
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    )));
    assert!(st.pair_now_clocks.is_empty());
    assert!(st.pair_context_memory.is_empty());
    assert!(!pair_dock_shown(&st));
}

#[test]
fn folded_without_deltas_matches_live() {
    let mut live = ChatState::new("/work");
    live.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    live.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    live.apply(AppMsg::Event(pair_event(300, "A", Some(0), tool_call("c1", "read", 1))));
    let now = Instant::now();
    live.apply_agent_delta("A", Some(0), 1, "text", "don", now);
    live.apply_agent_delta("A", Some(0), 1, "text", "e", now);
    live.apply(AppMsg::Event(pair_event(400, "A", Some(0), assistant("done", 5, 5, 0))));

    let mut folded = ChatState::new("/work");
    folded.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    folded.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    folded.apply(AppMsg::Event(pair_event(300, "A", Some(0), tool_call("c1", "read", 1))));
    folded.apply(AppMsg::Event(pair_event(400, "A", Some(0), assistant("done", 5, 5, 0))));

    assert_eq!(summary(&live), summary(&folded));
    assert_eq!(
        summary(&live.agent_step(0).unwrap().inner),
        summary(&folded.agent_step(0).unwrap().inner)
    );
    assert_eq!(live.tokens_written, folded.tokens_written);
}

#[test]
fn one_agent_turn_is_unchanged() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(env(
        200,
        "user/message",
        json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [{ "type": "text", "text": "hi" }] }),
    )));
    st.apply(AppMsg::Event(env(
        300,
        "assistant/message",
        json!({ "message": { "content": [{ "type": "text", "text": "hello" }] } }),
    )));
    st.apply(AppMsg::Event(env(
        400,
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    )));
    assert_eq!(
        summary(&st),
        vec![
            (ItemKind::User, "hi".into()),
            (ItemKind::AssistantText, "hello".into()),
        ]
    );
    assert!(st.pair_steps.is_empty());
}

#[test]
fn approval_names_its_agent() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::ApprovalRequest {
        id: 7,
        params: json!({
            "toolName": "bash", "target": "ls", "mode": "sandbox",
            "justification": "need it", "rule": "defer.x", "agent": "B",
        }),
    });
    let info = st.items[0].approval.as_ref().unwrap();
    assert_eq!(info.agent.as_deref(), Some("B"));
    assert_eq!(info.status, ApprovalStatus::Pending);
    let mut plain = ChatState::new("/work");
    plain.apply(AppMsg::ApprovalRequest {
        id: 8,
        params: json!({
            "toolName": "bash", "target": "ls", "mode": "sandbox",
            "justification": "need it", "rule": "defer.x",
        }),
    });
    assert_eq!(plain.items[0].approval.as_ref().unwrap().agent, None);
}

#[test]
fn the_pending_approval_of_the_main_list_makes_its_agent_ask_you() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
    let now = Instant::now();
    // Both agents stream: both write.
    for (agent, task) in [("A", Some(0)), ("B", Some(1))] {
        st.apply_agent_delta(agent, task, 1, "text", "abcd", now);
        st.apply_agent_delta(agent, task, 1, "text", "abcd", now + Duration::from_millis(300));
    }
    let at = now + Duration::from_millis(300);
    assert_eq!(agent_now_word(&st, "A", at), "writes");
    assert_eq!(agent_now_word(&st, "B", at), "writes");
    // An approval/request frame puts its card in the main list: B
    // asks you, A keeps writing.
    st.apply(AppMsg::ApprovalRequest {
        id: 7,
        params: json!({
            "toolName": "bash", "target": "ls", "mode": "sandbox",
            "justification": "need it", "rule": "defer.x", "agent": "B",
        }),
    });
    assert_eq!(agent_now_word(&st, "B", at), "asks you");
    assert_eq!(agent_now_word(&st, "A", at), "writes");
    // Answered: B is no longer "asks you".
    assert!(st.answer_approval(7, true));
    assert_eq!(agent_now_word(&st, "B", at), "writes");
}

#[test]
fn live_rate_sums_the_open_steps() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
    let start = Instant::now();
    // Each agent's deltas carry its own step's task — a delta with a
    // task and no open step is late and is ignored.
    for (agent, task) in [("A", 0usize), ("B", 1)] {
        st.apply_agent_delta(agent, Some(task), 1, "text", "abcd", start);
        st.apply_agent_delta(
            agent,
            Some(task),
            1,
            "text",
            "abcd",
            start + Duration::from_millis(300),
        );
    }
    let rate = st
        .live_rate(start + Duration::from_millis(300))
        .expect("both steps stream");
    // Each step: 8 chars over 300 ms at the default 0.28 tokens/char.
    assert!((rate - 2.0 * 8.0 * 0.28 / 0.3).abs() < 0.01);
}

#[test]
fn a_late_frame_with_a_task_opens_nothing() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "A", 0, "one", "write", false)));
    // A frame for the ended step, and a delta for it, open nothing.
    st.apply(AppMsg::Event(pair_event(
        400,
        "A",
        Some(0),
        assistant("late", 1, 1, 0),
    )));
    assert_eq!(st.items.len(), 1);
    assert!(
        st.apply_agent_delta("A", Some(0), 1, "text", "late", Instant::now())
            .is_none()
    );
    assert_eq!(st.items.len(), 1);
    // A task-null frame opens its implicit check step.
    st.apply(AppMsg::Event(pair_event(
        500,
        "A",
        None,
        assistant("planning", 1, 1, 0),
    )));
    assert_eq!(st.items.len(), 2);
    assert_eq!(st.agent_step(1).unwrap().word, "check");
}

#[test]
fn each_agents_task_null_frame_opens_its_own_implicit_step() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // B plans, A checks the plan: each opens its own implicit step.
    st.apply(AppMsg::Event(pair_event(
        200,
        "B",
        None,
        assistant("planning", 1, 1, 0),
    )));
    st.apply(AppMsg::Event(pair_event(
        300,
        "A",
        None,
        assistant("checking", 1, 1, 0),
    )));
    assert_eq!(
        agent_summaries(&st),
        vec![
            ("B".into(), "plan".into(), "Planning".into(), None, true),
            (
                "A".into(),
                "check".into(),
                "Checking the plan".into(),
                None,
                true
            ),
        ]
    );
}

#[test]
fn pair_plan_closes_both_agents_implicit_steps() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_event(
        200,
        "A",
        None,
        assistant("planning", 1, 1, 0),
    )));
    st.apply(AppMsg::Event(pair_event(
        300,
        "B",
        None,
        assistant("checking", 1, 1, 0),
    )));
    st.apply(AppMsg::Event(env(
        400,
        "pair/plan",
        json!({ "goal": "ship", "tasks": [{ "title": "one" }], "agent": "", "task": null }),
    )));
    // Both the plan step of B and the check step of A are closed.
    for index in [0, 1] {
        let step = st.agent_step(index).unwrap();
        assert!(!step.running);
        assert_eq!(step.end, Some(400));
    }
    assert!(st.pair_open.is_empty());
}

#[test]
fn a_second_check_after_a_correction_opens_no_third_step() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // B plans, A checks; a correction round follows and each agent's
    // frames arrive in its own open step — no third step opens.
    st.apply(AppMsg::Event(pair_event(
        200,
        "B",
        None,
        assistant("plan one", 1, 1, 0),
    )));
    st.apply(AppMsg::Event(pair_event(
        300,
        "A",
        None,
        assistant("check one", 1, 1, 0),
    )));
    st.apply(AppMsg::Event(pair_event(
        400,
        "B",
        None,
        assistant("plan two", 1, 1, 0),
    )));
    st.apply(AppMsg::Event(pair_event(
        500,
        "A",
        None,
        assistant("check two", 1, 1, 0),
    )));
    assert_eq!(st.items.len(), 2);
    assert_eq!(
        agent_summaries(&st),
        vec![
            ("B".into(), "plan".into(), "Planning".into(), None, true),
            (
                "A".into(),
                "check".into(),
                "Checking the plan".into(),
                None,
                true
            ),
        ]
    );
    // Each step's inner state holds both of its agent's messages.
    let texts = |index: usize| {
        st.agent_step(index)
            .unwrap()
            .inner
            .items
            .iter()
            .map(|item| item.text.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(texts(0), vec!["plan one".to_string(), "plan two".to_string()]);
    assert_eq!(
        texts(1),
        vec!["check one".to_string(), "check two".to_string()]
    );
    // A following pair/plan closes both.
    st.apply(AppMsg::Event(env(
        600,
        "pair/plan",
        json!({ "goal": "ship", "tasks": [{ "title": "one" }], "agent": "", "task": null }),
    )));
    for index in [0, 1] {
        let step = st.agent_step(index).unwrap();
        assert!(!step.running);
        assert_eq!(step.end, Some(600));
    }
    assert!(st.pair_open.is_empty());
}

#[test]
fn a_running_block_shows_the_last_8_rows_and_counts_the_earlier() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    let now = Instant::now();
    for i in 0..12 {
        // Each delta step starts a fresh text row in the inner state.
        let (idx, _ch, _effect) = st
            .apply_agent_delta("A", Some(0), (i + 1) as u64, "text", "x", now)
            .expect("open step takes the delta");
        assert_eq!(idx, 0);
    }
    let step = st.agent_step(0).unwrap();
    assert_eq!(step.inner.items.len(), 12);
    assert_eq!(step.inner_window_start(), 4);
    assert_eq!(step.earlier_inner_rows(), 4);
    // Showing them all drops the window.
    st.toggle_agent_show_all(0);
    assert_eq!(st.agent_step(0).unwrap().inner_window_start(), 0);
    assert_eq!(st.agent_step(0).unwrap().earlier_inner_rows(), 0);
}

#[test]
fn a_step_folds_when_it_ends_and_one_opened_stays_open() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
    assert!(st.agent_step(0).unwrap().is_open());
    assert!(st.agent_step(1).unwrap().is_open());
    // The person opens B's block while it runs.
    st.toggle_agent_step(1);
    st.apply(AppMsg::Event(pair_step(400, "A", 0, "one", "write", false)));
    st.apply(AppMsg::Event(pair_step(500, "B", 1, "two", "write", false)));
    assert!(!st.agent_step(0).unwrap().is_open());
    assert!(st.agent_step(1).unwrap().is_open());
    // A click on the folded line opens it, and another folds it.
    st.toggle_agent_step(0);
    assert!(st.agent_step(0).unwrap().is_open());
    st.toggle_agent_step(0);
    assert!(!st.agent_step(0).unwrap().is_open());
}

#[test]
fn agent_step_pair_pairs_the_two_current_steps_wherever_they_sit() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // Three plain items first, so the two steps open at 3 and 4.
    st.apply(AppMsg::Event(env(
        100,
        "user/message",
        json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [{ "type": "text", "text": "hi" }] }),
    )));
    st.apply(AppMsg::Event(env(
        150,
        "assistant/message",
        json!({ "message": { "content": [{ "type": "text", "text": "one" }] } }),
    )));
    st.apply(AppMsg::Event(env(
        160,
        "assistant/message",
        json!({ "message": { "content": [{ "type": "text", "text": "two" }] } }),
    )));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
    // The pair is the current step of A and of B, A first — adjacent
    // here, and still so with steps between them (the real-order test
    // below pairs 0 and 3).
    assert_eq!(agent_step_pair(&st), Some((3, 4)));
}

#[test]
fn agent_step_pair_refuses_when_an_agent_has_no_current_step() {
    // B open while A finished: A has no current step, None.
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
    st.apply(AppMsg::Event(pair_step(400, "A", 0, "one", "write", false)));
    assert!(!st.agent_step(0).unwrap().is_open());
    assert!(st.agent_step(1).unwrap().is_open());
    assert_eq!(agent_step_pair(&st), None);
    // A hand-opened finished step never counts either.
    st.toggle_agent_step(0);
    assert!(st.agent_step(0).unwrap().is_open());
    assert_eq!(agent_step_pair(&st), None);
    // Only B works: B has a current step, A none — still None.
    let mut only_b = ChatState::new("/work");
    only_b.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    only_b.apply(AppMsg::Event(pair_step(200, "B", 1, "two", "write", true)));
    assert_eq!(agent_step_pair(&only_b), None);
}

#[test]
fn a_join_keeps_the_writing_step_and_the_pair_skips_the_rows_between() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A writes task 1 while B reviews task 0.
    st.apply(AppMsg::Event(pair_step(200, "A", 1, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 0, "zero", "review", true)));
    // B ends its review.
    st.apply(AppMsg::Event(pair_step(400, "B", 0, "zero", "review", false)));
    // A joins task 0 while still writing task 1: the join closes
    // only its own key, the writing step stays open.
    st.apply(AppMsg::Event(pair_step(500, "A", 0, "zero", "join", true)));
    // An event for A task 1 arrives during the join, and another
    // after the join ends: both reach the step of task 1.
    st.apply(AppMsg::Event(pair_event(
        600,
        "A",
        Some(1),
        assistant("during", 1, 2, 0),
    )));
    st.apply(AppMsg::Event(pair_step(700, "A", 0, "zero", "join", false)));
    st.apply(AppMsg::Event(pair_event(800, "A", Some(1), assistant("after", 3, 4, 0))));
    // The step of task 1 stays open and holds both.
    let a1 = st.agent_step(0).unwrap();
    assert!(a1.running);
    assert_eq!(
        a1.inner
            .items
            .iter()
            .map(|item| item.text.clone())
            .collect::<Vec<_>>(),
        vec!["during".to_string(), "after".to_string()]
    );
    // The review and the join ended; only the writing step is open.
    assert!(!st.agent_step(1).unwrap().running);
    assert!(!st.agent_step(2).unwrap().running);
    assert_eq!(
        st.pair_open.keys().cloned().collect::<Vec<_>>(),
        vec![("A".to_string(), Some(1))]
    );
    // Then B writes task 2: A task 1 and B task 2 are the pair,
    // although other steps sit between them — and both rows are
    // marked, so the list measures them again.
    let ch = st.apply(AppMsg::Event(pair_step(900, "B", 2, "two", "write", true)));
    assert!(
        ch.agent_steps_changed.contains(&0) && ch.agent_steps_changed.contains(&3),
        "the pair rows were not marked: {:?}",
        ch.agent_steps_changed
    );
    assert_eq!(agent_step_pair(&st), Some((0, 3)));
    // The pair ends when B's write ends: both rows marked again.
    let ch = st.apply(AppMsg::Event(pair_step(1000, "B", 2, "two", "write", false)));
    assert!(
        ch.agent_steps_changed.contains(&0) && ch.agent_steps_changed.contains(&3),
        "the ending pair rows were not marked: {:?}",
        ch.agent_steps_changed
    );
    assert_eq!(agent_step_pair(&st), None);
}

#[test]
fn join_elapsed_reads_the_running_join_and_the_words_never_move() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A writes task 1, B reviews task 0 and ends it.
    st.apply(AppMsg::Event(pair_step(200, "A", 1, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 0, "zero", "review", true)));
    st.apply(AppMsg::Event(pair_step(400, "B", 0, "zero", "review", false)));
    let now = Instant::now();
    // No join runs: the task line keeps "tasks joined".
    assert_eq!(join_elapsed(&st), None);
    // A joins task 0 while still writing task 1.
    st.apply(AppMsg::Event(pair_step(500, "A", 0, "zero", "join", true)));
    // The agents' words never change — a join is not agent work: A
    // keeps its writing step, B waits.
    assert_ne!(agent_now_word(&st, "A", now), "waits");
    assert_eq!(agent_now_word(&st, "B", now), "waits");
    // The join's start is an epoch millisecond: set it back 42 s, so
    // the elapsed reads a real join time.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    st.agent_step_mut(2).unwrap().start = Some(now_ms - 42_000);
    let elapsed = join_elapsed(&st).expect("a join runs");
    let secs = elapsed.as_secs();
    assert!(
        (42..=43).contains(&secs),
        "the join's time is {elapsed:?}, not 42s"
    );
    // The join ends: between joins the line keeps "tasks joined".
    st.apply(AppMsg::Event(pair_step(600, "A", 0, "zero", "join", false)));
    assert_eq!(join_elapsed(&st), None);
    // A join running when the turn ends: the end closes every step,
    // and after the end the line keeps "tasks joined".
    st.apply(AppMsg::Event(pair_step(700, "A", 0, "zero", "join", true)));
    st.apply(AppMsg::Event(env(
        800,
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    )));
    assert_eq!(join_elapsed(&st), None);
}

#[test]
fn build_elapsed_reads_the_running_build_and_nothing_moves() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A writes task 1, B reviews task 0 and ends it.
    st.apply(AppMsg::Event(pair_step(200, "A", 1, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 0, "zero", "review", true)));
    st.apply(AppMsg::Event(pair_step(400, "B", 0, "zero", "review", false)));
    // A's step carries a rate sample: the average is 200 before any
    // build, and no build moves it.
    st.agent_step_mut(0).unwrap().inner.note_rate(1000, Duration::from_secs(5));
    assert_eq!(agent_avg_rate(&st, "A"), Some(200));
    // The plan: two tasks, both pending.
    st.apply(AppMsg::Event(env(
        450,
        "pair/plan",
        json!({
            "goal": "ship",
            "tasks": [{ "title": "zero" }, { "title": "one" }],
            "agent": "",
            "task": null,
        }),
    )));
    let all_pending = |st: &ChatState| {
        st.todos.as_ref().unwrap().iter().all(|t| t.status == TodoStatus::Pending)
    };
    assert!(all_pending(&st));
    let now = Instant::now();
    // No build runs: the task line keeps "tasks joined".
    assert_eq!(build_elapsed(&st), None);
    // B builds the last task while A still writes: a build is not
    // agent work, as a join is — the agents' words never change.
    st.apply(AppMsg::Event(pair_step(500, "B", 1, "cargo build --release", "build", true)));
    assert_ne!(agent_now_word(&st, "A", now), "waits");
    assert_eq!(agent_now_word(&st, "B", now), "waits");
    // The tasks' state never moves with a build: neither starting
    // nor ending puts a task in progress or completed.
    assert!(all_pending(&st));
    assert_eq!(agent_avg_rate(&st, "A"), Some(200));
    // The build's start is an epoch millisecond: set it back 42 s, so
    // the elapsed reads a real build time.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let build_index = st
        .pair_steps
        .iter()
        .find(|(_, step)| step.word == "build")
        .map(|(index, _)| *index)
        .expect("the build step is open");
    st.agent_step_mut(build_index).unwrap().start = Some(now_ms - 42_000);
    let elapsed = build_elapsed(&st).expect("a build runs");
    let secs = elapsed.as_secs();
    assert!(
        (42..=43).contains(&secs),
        "the build's time is {elapsed:?}, not 42s"
    );
    // The build ends: between builds the line keeps "tasks joined",
    // the tasks never moved and the average never moved.
    st.apply(AppMsg::Event(pair_step(600, "B", 1, "cargo build --release", "build", false)));
    assert_eq!(build_elapsed(&st), None);
    assert!(all_pending(&st));
    assert_eq!(agent_avg_rate(&st, "A"), Some(200));
    // A build running when the turn ends: the end closes every step,
    // and after the end the line keeps "tasks joined".
    st.apply(AppMsg::Event(pair_step(700, "B", 1, "cargo build --release", "build", true)));
    st.apply(AppMsg::Event(env(
        800,
        "turn/end",
        json!({ "reason": { "kind": "completed" } }),
    )));
    assert_eq!(build_elapsed(&st), None);
}

#[test]
fn piece_time_sums_the_write_and_the_fix_and_not_the_join() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A writes task 0 (200-700) and fixes it (800-1100); B joins it
    // (1200-1400) — the join does not count in the piece's time.
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(700, "A", 0, "one", "write", false)));
    st.apply(AppMsg::Event(pair_step(800, "A", 0, "one", "fix", true)));
    st.apply(AppMsg::Event(pair_step(1100, "A", 0, "one", "fix", false)));
    st.apply(AppMsg::Event(pair_step(1200, "B", 0, "one", "join", true)));
    st.apply(AppMsg::Event(pair_step(1400, "B", 0, "one", "join", false)));
    // The task never started: None.
    assert_eq!(piece_time(&st, 5), None);
    let (agent, time, running) = piece_time(&st, 0).expect("task 0 ran");
    // A wrote it: write 500 ms + fix 300 ms; the join's 200 ms are
    // not counted, and nothing runs now.
    assert_eq!(agent, "A");
    assert_eq!(time, Duration::from_millis(800));
    assert!(!running);
}

#[test]
fn only_b_working_gives_none_to_a() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A wrote a step that ended; now only B works.
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "A", 0, "one", "write", false)));
    st.apply(AppMsg::Event(pair_step(400, "B", 1, "two", "write", true)));
    st.apply(AppMsg::Event(pair_event(
        500,
        "B",
        Some(1),
        assistant("B text", 30, 40, 7),
    )));
    let now = Instant::now();
    let rows = open_agent_dock_values(&st, now);
    // Two entries, A first; A has no current step, so every value
    // of A is None, and B carries its own.
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].agent, "A");
    assert_eq!(rows[0].speed, None);
    assert_eq!(rows[0].context, None);
    assert_eq!(rows[0].context_window, None);
    assert_eq!(rows[0].cache, None);
    assert_eq!(rows[0].steps, None);
    assert_eq!(rows[1].agent, "B");
    assert_eq!(rows[1].context, Some(77));
    assert_eq!(rows[1].cache, Some(18));
    assert_eq!(rows[1].steps, Some(0));
    assert_eq!(
        st.open_agent_context_tokens(),
        vec![
            ("A".to_string(), None, None),
            ("B".to_string(), Some(77), None),
        ]
    );
}

#[test]
fn only_a_planning_lists_both_agents_with_b_all_none() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A task-null frame: only A has a step so far — B never had one.
    st.apply(AppMsg::Event(pair_event(
        200,
        "A",
        None,
        assistant("planning", 1, 2, 0),
    )));
    let now = Instant::now();
    let rows = open_agent_dock_values(&st, now);
    // Two entries, A first and B second: B has no step, so every
    // value of B is None; A carries its implicit step's.
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].agent, "A");
    assert_eq!(rows[1].agent, "B");
    assert_eq!(rows[1].speed, None);
    assert_eq!(rows[1].context, None);
    assert_eq!(rows[1].context_window, None);
    assert_eq!(rows[1].cache, None);
    assert_eq!(rows[1].steps, None);
    // The context tokens too: A's implicit step's, B none.
    assert_eq!(
        st.open_agent_context_tokens(),
        vec![
            ("A".to_string(), Some(3), None),
            ("B".to_string(), None, None),
        ]
    );
}

#[test]
fn open_agent_dock_values_reports_each_open_step() {
    let mut st = ChatState::new("/work");
    assert!(open_agent_dock_values(&st, Instant::now()).is_empty());
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "B", 1, "two", "write", true)));
    let now = Instant::now();
    // No deltas yet: speed is None, never invented.
    let rows = open_agent_dock_values(&st, now);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].agent, "A");
    assert_eq!(rows[1].agent, "B");
    assert_eq!(rows[0].speed, None);
    assert_eq!(rows[1].speed, None);
    assert_eq!(rows[0].context, None);
    // Usage fills context and cache; step/start fills the counter.
    st.apply(AppMsg::Event(pair_event(
        400,
        "A",
        Some(0),
        inner_env("step/start", json!({ "step": 2 })),
    )));
    st.apply(AppMsg::Event(pair_event(
        410,
        "A",
        Some(0),
        assistant("A text", 10, 20, 5),
    )));
    st.apply(AppMsg::Event(pair_event(
        420,
        "B",
        Some(1),
        assistant("B text", 30, 40, 7),
    )));
    let rows = open_agent_dock_values(&st, now);
    assert_eq!(rows[0].context, Some(35));
    assert_eq!(rows[0].cache, Some(33));
    assert_eq!(rows[0].steps, Some(2));
    assert_eq!(rows[1].context, Some(77));
    assert_eq!(rows[1].cache, Some(18));
    assert_eq!(rows[1].steps, Some(0));
    assert_eq!(rows[0].context_window, None);
    // Deltas give the speed; the other agent still has none.
    let later = now + Duration::from_millis(300);
    st.apply_agent_delta("A", Some(0), 1, "text", "abcd", now);
    st.apply_agent_delta("A", Some(0), 1, "text", "abcd", later);
    let rows = open_agent_dock_values(&st, later);
    assert!(rows[0].speed.is_some());
    assert_eq!(rows[1].speed, None);
    // A finished step the person opened by hand still counts.
    st.apply(AppMsg::Event(pair_step(500, "A", 0, "one", "write", false)));
    st.toggle_agent_step(0);
    let rows = open_agent_dock_values(&st, later);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].agent, "A");
}

#[test]
fn pair_side_by_side_at_the_thresholds() {
    assert!(pair_side_by_side(760.0));
    assert!(!pair_side_by_side(640.0));
}

#[test]
fn the_average_adds_two_steps_of_the_same_agent_and_not_the_other() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A has two steps (task 0 and task 1); B has one (task 2).
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "A", 1, "two", "write", true)));
    st.apply(AppMsg::Event(pair_step(400, "B", 2, "three", "write", true)));
    // Each step folds a rate sample into its own inner state.
    st.agent_step_mut(0).unwrap().inner.note_rate(500, Duration::from_millis(2000));
    st.agent_step_mut(1).unwrap().inner.note_rate(300, Duration::from_millis(1000));
    st.agent_step_mut(2).unwrap().inner.note_rate(900, Duration::from_millis(9000));
    // A adds its two steps — (500 + 300) over (2000 + 1000) ≈ 267 — and
    // B's sample is not counted in A's average.
    assert_eq!(agent_avg_rate(&st, "A"), Some(267));
    // B alone: 900 over 9000 = 100.
    assert_eq!(agent_avg_rate(&st, "B"), Some(100));
}

#[test]
fn the_now_time_restarts_on_a_new_word_and_not_on_a_short_pause() {
    let t0 = Instant::now();
    // Two minutes of "writes", 0.7 s of "reads", then "writes" again:
    // the word comes back within one second after it was left, so its
    // old start comes back — two minutes or more.
    let mut clock = NowWordClock::new("writes", t0);
    clock.update("reads", t0 + Duration::from_secs(120));
    let back = t0 + Duration::from_secs(120) + Duration::from_millis(700);
    clock.update("writes", back);
    assert!(
        clock.elapsed(back) >= Duration::from_secs(120),
        "the old start must come back: {}",
        clock.elapsed(back).as_secs_f32()
    );
    // With 1.5 s of "reads" the word does not come back within one
    // second: the change starts at the moment of the change.
    let mut clock = NowWordClock::new("writes", t0);
    clock.update("reads", t0 + Duration::from_secs(120));
    let back = t0 + Duration::from_secs(120) + Duration::from_millis(1500);
    clock.update("writes", back);
    assert_eq!(clock.elapsed(back), Duration::ZERO);
}

#[test]
fn the_word_is_waits_when_the_agent_has_no_step() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    // A has a step; B never had one — B waits.
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    let now = Instant::now();
    assert_eq!(agent_now_word(&st, "B", now), "waits");
    // A has a current step, so it is not waiting.
    assert_ne!(agent_now_word(&st, "A", now), "waits");
}

#[test]
fn the_running_tool_call_makes_the_agent_tool() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_event(300, "A", Some(0), tool_call("c1", "read", 1))));
    let now = Instant::now();
    assert_eq!(agent_now_word(&st, "A", now), "tool");
}

/// Tool call time piece 3: the dock's word carries the running call's own
/// time — the call started at its event time (1000), `now_ms` fixed.
#[test]
fn the_dock_word_carries_the_running_tool_call_time() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_event(300, "A", Some(0), tool_call("c1", "read", 1))));
    let now = Instant::now();
    // 34 s over: "tool 34 s". B has no step: it waits, word unchanged.
    let rows = open_pair_rows(&mut st, now, 35_000);
    assert_eq!(rows[0].now_word, "tool 34 s");
    assert_eq!(rows[1].now_word, "waits");
    // From one minute: "tool 1m 05s".
    let rows = open_pair_rows(&mut st, now, 66_000);
    assert_eq!(rows[0].now_word, "tool 1m 05s");
}

/// Tool call time piece 3: under 5 s the word stays "tool"; at exactly
/// 5 s it shows.
#[test]
fn the_dock_word_stays_tool_under_five_seconds() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_event(300, "A", Some(0), tool_call("c1", "read", 1))));
    let now = Instant::now();
    // 4 999 ms over: no time, the word stays "tool".
    let rows = open_pair_rows(&mut st, now, 5_999);
    assert_eq!(rows[0].now_word, "tool");
    // Exactly 5 s: "tool 5 s".
    let rows = open_pair_rows(&mut st, now, 6_000);
    assert_eq!(rows[0].now_word, "tool 5 s");
}

#[test]
fn the_running_step_without_tool_and_rate_makes_the_agent_reads() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "A", 0, "one", "write", true)));
    let now = Instant::now();
    assert_eq!(agent_now_word(&st, "A", now), "reads");
}

#[test]
fn the_work_ahead_step_is_separate_and_leaves_the_piece_as_if_it_did_not_exist() {
    // Two runs of the same turn: B writes piece 0, A works ahead on it
    // and is cut, B ends. One run carries the ahead step, the other does
    // not: the task list, the letter and the times are equal.
    let run = |with_ahead: bool| {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(env(150, "pair/plan", json!({ "tasks": [{ "title": "one" }] }))));
        st.apply(AppMsg::Event(pair_step(200, "B", 0, "one", "write", true)));
        if with_ahead {
            st.apply(AppMsg::Event(pair_step(300, "A", 0, "one", "ahead", true)));
            // A rate sample of the ahead step: it never joins the
            // average of A.
            st.agent_step_mut(1).unwrap().inner.note_rate(5000, Duration::from_secs(10));
            st.apply(AppMsg::Event(pair_step(400, "A", 0, "one", "ahead", false)));
        }
        st.apply(AppMsg::Event(pair_step(500, "B", 0, "one", "write", false)));
        st.apply(AppMsg::Event(env(600, "turn/end", json!({ "reason": { "kind": "completed" } }))));
        st
    };
    let with = run(true);
    let without = run(false);
    // The steps of A and B are separate: B's write and A's ahead, own
    // rows, own keys, both closed.
    assert_eq!(
        agent_summaries(&with),
        vec![
            ("B".into(), "write".into(), "one".into(), Some(0), false),
            ("A".into(), "ahead".into(), "one".into(), Some(0), false),
        ]
    );
    // The task list: B's write put the task in progress; the ahead step
    // never moves it.
    assert_eq!(with.todos, without.todos);
    assert_eq!(with.todos.as_ref().unwrap()[0].status, TodoStatus::InProgress);
    // The letter: B writes the piece in both runs, and the piece time
    // is the same.
    let piece_with = piece_time(&with, 0);
    let piece_without = piece_time(&without, 0);
    assert_eq!(piece_with, piece_without);
    assert_eq!(
        piece_with.map(|(agent, _time, running)| (agent, running)),
        Some(("B".to_string(), false))
    );
    // The times: the ended rows' sums equal, A at 0 (no piece step) and
    // B at the write's 300 ms.
    let rows_with = ended_pair_rows(&with);
    let rows_without = ended_pair_rows(&without);
    assert_eq!(rows_with.len(), 2);
    for (w, wo) in rows_with.iter().zip(rows_without.iter()) {
        assert_eq!(w.agent, wo.agent);
        assert_eq!(w.now_word, wo.now_word);
        assert_eq!(w.now_elapsed, wo.now_elapsed);
        assert_eq!(w.avg, wo.avg);
    }
    assert_eq!(rows_with[0].agent, "A");
    assert_eq!(rows_with[0].now_elapsed, Duration::ZERO);
    assert_eq!(rows_with[1].agent, "B");
    assert_eq!(rows_with[1].now_elapsed, Duration::from_millis(300));
    // The average of A: the rate sample of the ahead step never joins.
    assert_eq!(agent_avg_rate(&with, "A"), agent_avg_rate(&without, "A"));
    assert_eq!(agent_avg_rate(&with, "A"), None);
}

#[test]
fn the_ahead_step_makes_the_agent_zone_show_ahead() {
    let mut st = ChatState::new("/work");
    st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
    st.apply(AppMsg::Event(pair_step(200, "B", 0, "one", "write", true)));
    st.apply(AppMsg::Event(pair_step(300, "A", 0, "one", "ahead", true)));
    let now = Instant::now();
    // A's zone shows the work ahead while it runs, in place of the
    // waiting text; B's own word is not changed by it.
    assert_eq!(agent_now_word(&st, "A", now), "ahead");
    assert_ne!(agent_now_word(&st, "B", now), "ahead");
}

#[test]
fn the_early_write_step_changes_nothing_in_the_task_list_the_letter_and_the_times() {
    // Two runs of the same turn: B writes piece 0, A begins piece 1
    // early on top of B's unfinished work. One run carries `"early":
    // true` on A's write step, the other does not: the task list, the
    // letters and the times are equal.
    let run = |with_early: bool| {
        let mut st = ChatState::new("/work");
        st.apply(AppMsg::Event(env(100, "turn/start", json!({ "turn": 1 }))));
        st.apply(AppMsg::Event(env(150, "pair/plan", json!({ "tasks": [{ "title": "one" }, { "title": "two" }] }))));
        st.apply(AppMsg::Event(pair_step(200, "B", 0, "one", "write", true)));
        if with_early {
            st.apply(AppMsg::Event(env(300, "pair/step", json!({
                "agent": "A", "task": 1, "title": "two", "step": "write", "started": true, "early": true,
            }))));
        } else {
            st.apply(AppMsg::Event(pair_step(300, "A", 1, "two", "write", true)));
        }
        st.apply(AppMsg::Event(pair_step(400, "A", 1, "two", "write", false)));
        st.apply(AppMsg::Event(pair_step(500, "B", 0, "one", "write", false)));
        st.apply(AppMsg::Event(env(600, "turn/end", json!({ "reason": { "kind": "completed" } }))));
        st
    };
    let with = run(true);
    let without = run(false);
    // The early step is a write like any other: same todo status, same
    // letter, same times.
    assert_eq!(with.todos, without.todos);
    let piece_with = piece_time(&with, 1);
    let piece_without = piece_time(&without, 1);
    assert_eq!(piece_with, piece_without);
    assert_eq!(
        piece_with.map(|(agent, _time, running)| (agent, running)),
        Some(("A".to_string(), false))
    );
    // The times: the ended rows' fields equal, A at its write's 100 ms
    // and B at its write's 300 ms.
    let rows_with = ended_pair_rows(&with);
    let rows_without = ended_pair_rows(&without);
    assert_eq!(rows_with.len(), 2);
    for (w, wo) in rows_with.iter().zip(rows_without.iter()) {
        assert_eq!(w.agent, wo.agent);
        assert_eq!(w.now_word, wo.now_word);
        assert_eq!(w.now_elapsed, wo.now_elapsed);
        assert_eq!(w.avg, wo.avg);
    }
    assert_eq!(rows_with[0].agent, "A");
    assert_eq!(rows_with[0].now_elapsed, Duration::from_millis(100));
    assert_eq!(rows_with[1].agent, "B");
    assert_eq!(rows_with[1].now_elapsed, Duration::from_millis(300));
}
