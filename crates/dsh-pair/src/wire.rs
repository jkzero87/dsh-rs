//! wire — the JSON-lines wire `dsh-pair go` speaks to its two agents: one
//! compact JSON object per line, in each direction. The Out frames are
//! `plan` (the plan JSON itself), `step` (one step line), `frame` (one
//! frame of an agent, verbatim) and `final` (the end text); the only In
//! frame is `approval` (the answer to an approval request). On the wire
//! `agent` is `"A"` or `"B"`, `task` is a number or null while planning,
//! and `started` is a bool. [`out_line_json`] builds the JSON of an Out
//! frame; [`parse_in_line`] reads one In frame from a line of text.

/// One Out frame of the wire.
pub enum OutLine {
    /// The plan: the plan JSON itself, as [`crate::plan::Plan::parse`]
    /// reads it.
    Plan(serde_json::Value),
    /// One step line: the agent that does the step (`"A"` or `"B"`), the
    /// task id, its title, the word of the step (`write`, `review`,
    /// `fix`, `join`, as [`crate::pair::What::word`] gives), whether the
    /// step started or ended, and whether the step is an early write: the
    /// agent began the piece on top of the unfinished work of the other
    /// one. The JSON carries `"early": true` only when it is true.
    Step {
        agent: &'static str,
        task: usize,
        title: String,
        step: &'static str,
        started: bool,
        early: bool,
    },
    /// One frame of an agent, verbatim: the agent, the task it is about
    /// (null while planning), and the frame JSON as it came.
    Frame {
        agent: &'static str,
        task: Option<usize>,
        frame: serde_json::Value,
    },
    /// The end of the run: whether it is ok, and the final text.
    Final { ok: bool, text: String },
}

/// The JSON of one Out frame, one compact object.
pub fn out_line_json(line: &OutLine) -> serde_json::Value {
    match line {
        OutLine::Plan(plan) => serde_json::json!({
            "kind": "plan",
            "plan": plan,
        }),
        OutLine::Step {
            agent,
            task,
            title,
            step,
            started,
            early,
        } => {
            let mut line = serde_json::json!({
                "kind": "step",
                "agent": agent,
                "task": task,
                "title": title,
                "step": step,
                "started": started,
            });
            // The early flag goes on the wire only when it is true, so the
            // lines of today stay as they are.
            if *early {
                line["early"] = serde_json::json!(true);
            }
            line
        }
        OutLine::Frame { agent, task, frame } => serde_json::json!({
            "kind": "frame",
            "agent": agent,
            "task": task,
            "frame": frame,
        }),
        OutLine::Final { ok, text } => serde_json::json!({
            "kind": "final",
            "ok": ok,
            "text": text,
        }),
    }
}

/// One In frame of the wire.
#[derive(Debug)]
pub enum InLine {
    /// The answer to an approval request: the agent that asked, the id of
    /// the request as it was sent, and the outcome.
    Approval {
        agent: String,
        id: serde_json::Value,
        outcome: String,
    },
}

/// Reads one In frame from one line of text: the frame, or an Err naming
/// the fault (bad JSON, a missing or unknown field, a wrong type).
pub fn parse_in_line(text: &str) -> Result<InLine, String> {
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| format!("the line is not JSON: {e}"))?;
    let serde_json::Value::Object(obj) = value else {
        return Err("the line is not a JSON object".to_string());
    };
    match obj.get("kind").and_then(serde_json::Value::as_str) {
        Some("approval") => {}
        Some(other) => {
            return Err(format!(
                "the line is of the unknown kind {other}: only approval answers"
            ))
        }
        None => return Err("the line has no kind: only approval answers".to_string()),
    }
    let agent = obj
        .get("agent")
        .and_then(serde_json::Value::as_str)
        .ok_or("the agent field is missing or not a string")?
        .to_string();
    let id = obj.get("id").cloned().ok_or("the id field is missing")?;
    let outcome = obj
        .get("outcome")
        .and_then(serde_json::Value::as_str)
        .ok_or("the outcome field is missing or not a string")?
        .to_string();
    Ok(InLine::Approval { agent, id, outcome })
}

#[cfg(test)]
mod tests {
    use super::{InLine, OutLine, out_line_json, parse_in_line};
    use serde_json::{json, Value};

    /// Reads one written Out line back and checks the wire fields.
    fn read_back(line: &OutLine) -> Value {
        serde_json::from_str(&out_line_json(line).to_string())
            .expect("the written line is not JSON")
    }

    /// Every Out line writes and reads back with the fields of the wire.
    #[test]
    fn every_out_line_writes_and_reads_back() {
        let plan = json!({"goal": "g", "tasks": []});
        let back = read_back(&OutLine::Plan(plan.clone()));
        assert_eq!(back["kind"], json!("plan"));
        assert_eq!(back["plan"], plan);

        let back = read_back(&OutLine::Step {
            agent: "A",
            task: 0,
            title: "t".to_string(),
            step: "write",
            started: true,
            early: false,
        });
        assert_eq!(
            back,
            json!({"kind": "step", "agent": "A", "task": 0, "title": "t", "step": "write", "started": true})
        );

        let frame = json!({"jsonrpc": "2.0", "id": 7, "method": "approval/request"});
        let back = read_back(&OutLine::Frame {
            agent: "A",
            task: Some(0),
            frame: frame.clone(),
        });
        assert_eq!(back["kind"], json!("frame"));
        assert_eq!(back["agent"], json!("A"));
        assert_eq!(back["task"], json!(0));
        assert_eq!(back["frame"], frame);

        let back = read_back(&OutLine::Frame {
            agent: "B",
            task: None,
            frame: json!({"jsonrpc": "2.0", "method": "session/status"}),
        });
        assert_eq!(back["agent"], json!("B"));
        assert_eq!(back["task"], Value::Null);

        let back = read_back(&OutLine::Final {
            ok: true,
            text: "done".to_string(),
        });
        assert_eq!(
            back,
            json!({"kind": "final", "ok": true, "text": "done"})
        );
    }

    /// The early flag of a step line: `"early": true` beside the fields of
    /// today when the step is early, and no `early` key when it is not, so
    /// every line of today stays byte for byte.
    #[test]
    fn the_step_line_carries_early_only_when_true() {
        let early = read_back(&OutLine::Step {
            agent: "A",
            task: 0,
            title: "t".to_string(),
            step: "write",
            started: true,
            early: true,
        });
        assert_eq!(
            early,
            json!({"kind": "step", "agent": "A", "task": 0, "title": "t", "step": "write", "started": true, "early": true})
        );

        let plain = read_back(&OutLine::Step {
            agent: "A",
            task: 0,
            title: "t".to_string(),
            step: "write",
            started: true,
            early: false,
        });
        assert_eq!(
            plain,
            json!({"kind": "step", "agent": "A", "task": 0, "title": "t", "step": "write", "started": true})
        );
        assert!(plain.get("early").is_none());
    }

    /// The In line: a good approval reads back with its fields and the id
    /// kept as it came; every fault names itself in the Err.
    #[test]
    fn the_in_line_reads_good_and_bad_inputs() {
        let ok = parse_in_line(
            r#"{"kind":"approval","agent":"A","id":7,"outcome":"approved"}"#,
        )
        .expect("the good line is an Err");
        match ok {
            InLine::Approval { agent, id, outcome } => {
                assert_eq!(agent, "A");
                assert_eq!(id, json!(7));
                assert_eq!(outcome, "approved");
            }
        }
        let ok = parse_in_line(
            r#"{"kind":"approval","agent":"B","id":{"a":[1,2]},"outcome":"rejected"}"#,
        )
        .expect("the good line with an object id is an Err");
        match ok {
            InLine::Approval { agent, id, outcome } => {
                assert_eq!(agent, "B");
                assert_eq!(id, json!({"a": [1, 2]}));
                assert_eq!(outcome, "rejected");
            }
        }
        for (bad, names) in [
            ("nope", "not JSON"),
            ("[1,2]", "not a JSON object"),
            (r#"{"agent":"A","id":1,"outcome":"x"}"#, "no kind"),
            (r#"{"kind":"plan"}"#, "unknown kind"),
            (r#"{"kind":"approval","id":1,"outcome":"x"}"#, "agent"),
            (r#"{"kind":"approval","agent":7,"id":1,"outcome":"x"}"#, "agent"),
            (r#"{"kind":"approval","agent":"A","outcome":"x"}"#, "id"),
            (r#"{"kind":"approval","agent":"A","id":1}"#, "outcome"),
            (r#"{"kind":"approval","agent":"A","id":1,"outcome":true}"#, "outcome"),
        ] {
            let err = parse_in_line(bad).expect_err(&format!("the bad line is ok: {bad}"));
            assert!(
                err.to_lowercase().contains(&names.to_lowercase()),
                "the fault {names:?} is not named in {err:?} for {bad:?}"
            );
        }
    }
}