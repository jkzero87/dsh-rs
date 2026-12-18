//! The agent loop: ask the model with the conversation's request, split the
//! reply into text, reasoning and tool calls, and either stop or push the
//! assistant message, run the calls and push one tool result per call.
//!
//! Tool calls run one at a time (parallel reads are piece 8b). Known gap:
//! dsh re-serializes tool-call arguments before sending them back
//! (packages/llm/llm-pi-ai/src/stream.ts:318), while this sends the model's
//! text unchanged; both are equal in this recording.

use dsh_llm::{Block, Turn};

use crate::conversation::Conversation;
use crate::{Message, ToolCall};

/// The model side of the loop: one call produces one turn from a request.
pub trait Model {
    fn turn(&mut self, request: &str) -> Result<Turn, String>;
}

/// The tool side of the loop. A tool failure is text for the model, not a
/// loop error: `call` always returns the text to send back for that call.
pub trait Tools {
    fn call(&mut self, call: &ToolCall) -> String;
}

/// Why the loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The model answered without tool calls.
    Finished,
    /// The model's reply was cut by the token limit; its tool calls were
    /// not run, because the arguments may be cut.
    TokenLimit,
    /// The loop reached its step limit.
    StepLimit,
}

/// How the loop ended and what the last reply said.
#[derive(Debug)]
pub struct Outcome {
    pub stop: Stop,
    pub steps: u32,
    /// The text of the last reply, empty if it had none.
    pub text: String,
}

/// Runs the loop over one conversation, up to `max_steps` model steps.
///
/// Each step asks the model with [`Conversation::request`]; an error from
/// the model ends the loop with that error. A reply cut by the token limit
/// stops with [`Stop::TokenLimit`] without running its tool calls. A reply
/// without tool calls stops with [`Stop::Finished`]. Otherwise the assistant
/// message is pushed, the calls are run in order, and one tool result is
/// pushed per call. After `max_steps` steps: [`Stop::StepLimit`].
pub fn run(
    conversation: &mut Conversation,
    model: &mut impl Model,
    tools: &mut impl Tools,
    max_steps: u32,
) -> Result<Outcome, String> {
    // The text of the last reply that carried tool calls, for a StepLimit
    // outcome; a reply that ends the loop returns its text directly.
    let mut last_text = String::new();
    for step in 1..=max_steps {
        let request = conversation.request();
        let turn = model.turn(request)?;
        // Split the reply by moving the strings out of the blocks, without
        // cloning: the parser produces at most one text and one reasoning
        // block, so assigning each string out is the whole content.
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut calls = Vec::new();
        for block in turn.content {
            match block {
                Block::Reasoning(t) => reasoning = t,
                Block::Text(t) => text = t,
                Block::ToolCall {
                    id, name, arguments,
                } => calls.push(ToolCall {
                    id,
                    name,
                    arguments,
                }),
            }
        }
        // A reply cut by the token limit may have cut tool-call arguments:
        // stop without running them.
        if turn.stop_reason == "length" {
            return Ok(Outcome {
                stop: Stop::TokenLimit,
                steps: step,
                text,
            });
        }
        if calls.is_empty() {
            return Ok(Outcome {
                stop: Stop::Finished,
                steps: step,
                text,
            });
        }
        // The assistant message owns the reply's parts; push it, then take
        // the parts back out: run the calls in order, and keep the reply's
        // text for a possible StepLimit outcome.
        let assistant = Message::Assistant {
            content: if text.is_empty() {
                None
            } else {
                Some(text)
            },
            reasoning_content: reasoning,
            tool_calls: calls,
        };
        conversation.push(&assistant);
        match assistant {
            Message::Assistant {
                content,
                tool_calls,
                ..
            } => {
                for call in &tool_calls {
                    let result = tools.call(call);
                    conversation.push(&Message::ToolResult {
                        content: result,
                        tool_call_id: call.id.clone(),
                    });
                }
                last_text = content.unwrap_or_default();
            }
            Message::User(_) | Message::ToolResult { .. } => {
                unreachable!("the assistant message was just built above")
            }
        }
    }
    Ok(Outcome {
        stop: Stop::StepLimit,
        steps: max_steps,
        text: last_text,
    })
}