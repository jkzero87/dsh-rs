# Chapter 10 — Prompt and reply

Sources read for this chapter, on 2026-12-31: `crates/engine-prompt/src` —
lib.rs (92 lines), frontend.rs (944), encoder.rs (342), pyfmt.rs (360) — and
`crates/engine-reply/src/lib.rs` (1652 lines).

## What this part is for

- `engine-prompt` is the way in: it turns one OpenAI-style chat completion
  request body into the ordered prompt segments the Qwen4 model expects.
- `engine-reply` is the way out: it takes the token ids the model writes, one
  at a time, and turns them into reply events while the tokens arrive.
- The events keep the three kinds of output apart: reasoning (thinking),
  plain text, and tool calls (a tool the model asks to run, with its
  arguments).
- Both crates mirror Basalt 0.9.0 (the Python reference engine) byte for
  byte; the Rust code comments name every deliberate deviation.
- `engine-wire` is the caller: it joins the segments and sends them as the
  PROMPT command, and feeds the reply tokens to `ReplyParser` for the SSE
  stream (chapter 9).

## The big picture

Two crates at the two ends of one model turn: the prompt side runs once per
request, the reply side once per token of the answer.

```
 request body (OpenAI-style JSON: messages, tools, effort)
   |
   v
 engine-prompt
   |  frontend::convert      body -> internal messages + tools + effort
   |  encoder::render_all    messages -> ordered Vec<Segment> (pyfmt: Python bytes)
   v
 Vec<Segment> { text, special }   <- engine-wire joins them, tokenizes,
   |                                 sends the PROMPT line to the engine
   v
 model writes token ids (one u32 each)
   |
   v
 engine-reply
   |  ReplyParser::new       scans the vocabulary for the 4 control tags,
   |                         reads the tool schemas
   |  ReplyParser::push(id)  id -> text bytes -> state machine -> events
   |  ReplyParser::finish    resolves what the reply left open
   v
 Vec<Event>: Reasoning / Text / ToolStart / ToolArgs / ToolCall
   |  engine-wire's ChatStream turns each event into an SSE chunk
```

Terms used below, explained once:

- **token**: the smallest unit the model reads or writes, a number (an id)
  that stands for a piece of text in the model's vocabulary; the **tokenizer**
  maps ids to bytes and back.
- **segment**: one piece of prompt text plus a `special` flag. A special
  segment's text may contain protocol delimiters (the tags below) that the
  model recognizes as control tokens; a data segment's text can never inject
  them, because its delimiters stay plain data.
- **control tag**: one of the four literal tags `<think>`, `</think>`,
  `<tool_call>`, `</tool_call>` that mark structure inside the model's text.
- **Cow**: Rust's "borrowed or owned" string type; most segment text is
  borrowed from the request body, only built text is owned.
- **state machine**: a parser that keeps a small state and decides what each
  input means for it. Here: thinking, content, or inside a call body.
- **holdback**: in the reply parser, a few trailing bytes of a parameter
  value that are not streamed out yet, because they might turn out to be the
  start of a closing tag.

## How it works step by step

### The prompt side, in order

1. **`render` checks the shape** (`lib.rs`). If the request body is not a
   JSON object, it returns `Err("request body must be an object")`. No
   parsing happens before this check.

2. **`frontend::convert` splits the body in four** (`frontend.rs`): the
   messages, the tool specs (or `None`), the thinking effort, and the
   `skip_thought` flag. Each part has its own converter.

3. **`convert_messages` reads each message** (`convert_msg`). The role string
   maps: `developer` and `system` both become `Role::System`, plus `user`,
   `assistant`, `tool`; anything else is kept as `Role::Other` and the
   encoder rejects it later. The content goes through `parts_of`, the
   reasoning through the `reasoning_content` field, and the calls through
   `tool_call_of`.

4. **Content becomes one of three shapes** (`parts_of`, `parts_from_list`).
   A plain string becomes `Content::Text`. A list of text parts becomes
   `Content::Parts` (one entry per part) when there is more than one, else a
   single `Content::Text`. A list holding an image part becomes
   `Content::Mixed`, keeping every part in its place. Video, audio and
   document parts are errors here (Basalt renders them; documented
   deviation). Images in system or assistant messages are an error too.

5. **Two fix-ups run over the whole list.** `order_tool_results` restores a
   complete, unambiguous run of tool results to the assistant's call order:
   same count of results as calls, every id a non-empty string, no
   duplicates, identical id sets — then a stable sort by the call rank.
   `late_system_to_user` turns any system message after the first into a
   user message, because the template allows system only first.

6. **`thinking_effort` collapses every thinking field into one level**
   (`Effort`: Off, Low, High, Xhigh). It reads `reasoning_budget` (0 turns
   off, negative means unbounded, positive tiers by size), then the
   `reasoning_effort` string (or `reasoning.effort`), then `reasoning.enabled
   == false`, `enable_thinking == false`, and the `chat_template_kwargs`
   spellings. Off from any field wins over everything else. `medium` becomes
   high, `max`/`xhigh` become xhigh; anything else outside the supported set
   is an error. The default, with no field at all, is High.

7. **`encoder::render_all` validates and renders.** First it rejects any
   `Role::Other` with the Basalt error text. Then it builds the segment list:
   - the effort instruction ("Reasoning effort is set to high." and friends)
     is always the first system message — the comment says tools_target is
     therefore always 0;
   - each system message renders with `render_system` (tag, content, optional
     tools block, tag);
   - user and tool messages wrap their content in `<|im_start|>...` /
     `<|im_end|>` tags;
   - assistant messages go through `render_assistant`: the content block gets
     its outer whitespace trimmed at the data-text boundaries, then exactly
     one tight think block (`<think>` + reasoning + `</think>`), then each
     tool call.

8. **The tools block is fixed template text** (`render_tools_block`): a
   `# Tools` header, the schemas between `<tools>` tags, and the exact
   `<tool_call>` format example. Each schema is rendered by `render_tool_spec`
   with `pyfmt::py_json`, the Python-compatible JSON writer.

9. **The generation prompt closes the list** (`render_all`):
   `<|im_start|>assistant\n` then `<think>`, and `</think>` right after it
   when thinking is off or `skip_thought` is exactly `true`. The comment
   explains why: the prompt cache of the conversation still matches, and the
   answer is plain text from its first token.

10. **`pyfmt` supplies the exact Python bytes** wherever Basalt would print
    a value: `py_repr`/`py_repr_str` for error texts, `py_json` for schemas
    and arguments, `py_float_repr` for floats, `py_truthy` for Python
    truthiness, `py_strip` for Python whitespace (including U+001C..U+001F).
    This is why error messages can match Basalt's ValueError strings byte
    for byte.

### The reply side, in order

1. **`ReplyParser::new` prepares** (`lib.rs`). `scan_control_ids` walks the
   vocabulary (up to `ID_SCAN_MAX` ids, stopping when all four tags are
   found) and records the id whose raw bytes spell each control tag. A
   missing tag is `ReplyError::MissingControlTag`. Then each tool schema is
   read: nameless entries are skipped, and a `parameters` schema using
   `oneOf`, `anyOf`, `allOf` or `$ref` anywhere is
   `ReplyError::ForbiddenSchema` — the parser has no union variants to
   resolve. `properties_of` keeps name -> JSON type per tool. The initial
   state is `Reasoning` when thinking is on, else `Content`.

2. **`push` takes one token id.** If the id is one of the four control ids,
   any held incomplete UTF-8 tail is first flushed as one U+FFFD character,
   then `control` runs the tag. Otherwise the token's bytes go through
   `decode_utf8_inc` (Python's incremental decoder with errors="replace":
   complete sequences decode, invalid ones become one U+FFFD, a valid but
   incomplete tail is held) and the text goes to `feed_text`. An unknown id
   produces nothing, like Basalt's detokenizer.

3. **`feed_text` routes by state.** In `Call` state the text is appended to
   the call body and the streaming scan runs. Otherwise the line/fence
   `Tracker` sees the text, a pending `<tool_call>` rest grows and is
   resolved, the `lead` flag strips leading newlines from the first content
   after a call ends, and the text leaves as `Event::Reasoning` or
   `Event::Text` — decided by `kind()`: reasoning when the state is
   `Reasoning`, or when `think_open` marks the window after a call opened
   from reasoning.

4. **`control` acts on each tag.**
   - While a pending window exists, the tag first resolves the window as
     plain text, then acts.
   - `<think>`: inert here — its literal text joins the event it lands in.
   - `</think>`: closes the reasoning window (state becomes `Content`,
     `think_open` and `lead` clear); inert otherwise.
   - `<tool_call>`: opens a call directly when in content and not in the
     reasoning window; otherwise it opens a *pending* window only when the
     tracker says the mark sits at the start of a line outside code;
     otherwise it is literal text.
   - `</tool_call>`: ends the call when in `Call` state; inert otherwise.

5. **The pending window decides by its rest** (`resolve_pending`). The held
   rest is whitespace-trimmed: if it starts with `<function=`, the call
   opens and the held text becomes the call body; if it is a proper prefix
   of `<function=`, more text is held; anything else, the mark plus the rest
   is emitted as reasoning text.

6. **Inside a call, a streaming scan runs** (`scan` with `ScanState`).
   `Name` finds `<function=NAME>` and emits `ToolStart` (name + a fresh id
   from `call_id`, "call_" + 12 random bytes) plus `ToolArgs("{")`.
   `Between` waits for the next `<parameter=` at the start of the rest and
   emits the key chunk; `</function>` emits `ToolArgs("}")` and sets `Done`.
   `Str` (string-typed property) streams the value with holdbacks: a trailing
   proper prefix of `</parameter>`, a complete close not yet confirmed, and
   an unresolved close candidate (`find_stream_hold`, Basalt's end == -2).
   `Raw` (typed or unknown property) waits for a confirmed close and emits
   the decoded value as one event. `find_structural_param_close` decides
   which `</parameter>` is structural via `check_param_close` (what follows
   it decides), a same-name reopen spans the value for string/unknown
   properties, and a quoted-open guard rejects closes nested in quoted calls.

7. **`end_call` parses the finished body.** It appends the close tag to the
   scan view, runs the final scan, then `close_scan` closes a JSON that
   ended without a clean `</function>`. Then `parse_tool_call` parses the
   body: `<function=NAME>` then `<parameter=P>` value pairs, values decoded
   against the schema (`decode_param`: a string property takes the value as
   is; anything else takes the JSON parse when it parses, the raw string
   when it does not; duplicate keys: last wins). A body that does not parse
   is emitted as tagged text (`<tool_call>` + body + `</tool_call>`).

8. **`finish` ends the reply.** A pending rest resolves as plain text. In
   `Call` state, the final scan runs; an announced call whose scan reached
   `Done` is parsed into a `ToolCall` event (empty arguments when the parse
   fails); announced but not done is dropped; not announced and not capped
   falls back to text. Held UTF-8 bytes are never flushed here — the
   comment says Basalt has no final decode, so they are lost.

## The important types and functions

`engine-prompt`:

- `Segment` (`lib.rs`) — one rendered piece: borrowed-or-owned text plus the
  `special` flag.
- `render` / `render_with_images` (`lib.rs`) — the two public entries; the
  second also hands out the image sources in render order, because tool
  results may be reordered.
- `convert` (`frontend.rs`) — splits the body into `(msgs, tools, effort,
  skip_thought)`.
- `convert_msg`, `parts_of`, `parts_from_list` (`frontend.rs`) — one message
  and its content into the internal shapes; the image/video/audio/document
  rules live here.
- `order_tool_results`, `late_system_to_user` (`frontend.rs`) — the two
  whole-list fix-ups after conversion.
- `normalize_args`, `tool_call_of`, `convert_tools` (`frontend.rs`) — a tool
  call's arguments in all their spellings, and the tools list into
  `ToolSpec::AsIs` or `ToolSpec::Wrapped`.
- `thinking_effort`, `apply_effort`, `budget_effect` (`frontend.rs`) — every
  thinking field collapsed into the four `Effort` levels.
- `render_all`, `render_system`, `render_assistant`, `render_tools_block`,
  `render_tool_call` (`encoder.rs`) — the segment list builder and its
  three message kinds plus the tools block; `trim_front`/`trim_back` keep
  the borrow on the outer-whitespace trims.
- `pyfmt` module (`pyfmt.rs`) — Python-exact bytes: `py_strip`, `py_repr`,
  `py_json`, `py_float_repr`, `py_truthy`, `py_type_name`.

`engine-reply` (`lib.rs` unless noted):

- `Event` — the five reply events: `Reasoning(String)`, `Text(String)`,
  `ToolStart { name, id }`, `ToolArgs(String)`, `ToolCall { name,
  arguments }`.
- `ReplyError` — `MissingControlTag` or `ForbiddenSchema`.
- `ReplyParser` — the parser struct: control ids, the three-state machine
  (`State`: `Reasoning`, `Content`, `Call`), the pending window, the call
  body, held bytes, the `Tracker`, the tool property map, the scan state.
- `new` — builds the parser (vocabulary scan + schema reading). `push` — one
  token id in, the events it produced out. `finish` — end-of-reply resolution.
- `control`, `inert`, `resolve_pending`, `open_call`, `end_call` — the
  control-tag actions and the pending window.
- `scan`, `scan_name`, `scan_between`, `scan_str`, `scan_raw`,
  `close_scan` — the streaming scan and its states.
- `find_structural_param_close`, `check_param_close`, `find_stream_hold`,
  `reopens_same_param`, `hold_param_close` — which close is real, and how
  much to hold back.
- `parse_tool_call`, `find_param_value`, `decode_param` — the final parse of
  a call body and its argument decoding.
- `Tracker`, `eval_line`, `in_code`, `opens` — line and fence tracking for
  the pending-open check (ported from Basalt's `CodeTracker`).
- `decode_utf8_inc` — incremental UTF-8 decoding with replacement;
  `scan_control_ids` — the four control tag ids in the vocabulary;
  `call_id` — the fresh call id ("call_" + 12 random bytes as hex).

## One real example, start to end

Request body:

```json
{"messages": [
  {"role": "system", "content": "You are helpful."},
  {"role": "user", "content": "what time is it?"}],
 "tools": [{"type": "function",
            "function": {"name": "get_time"}}]}
```

No effort field, so the effort is the default High, thinking on.

Prompt side. `convert` gives two messages (system, user) and one
`ToolSpec::Wrapped` spec (the entry has `type: "function"`, so the inner
function object is wrapped). `render_all` then builds, in order:

1. special `<|im_start|>system\n`
2. data `Reasoning effort is set to high.`
3. special `\n\n` (content exists, so the separator is allowed)
4. special `# Tools` header up to `<tools>\n`, then data
   `{"type": "function", "function": {"name": "get_time"}}`, then special `\n`
5. special `</tools>` text up to and including `<tool_call>\n`, then data
   the fixed format template `<function={function-name}>...`, then special
   `</tool_call>`
6. special `<|im_end|>\n`
7. special `<|im_start|>user\n`, data `what time is it?`, special `<|im_end|>\n`
8. special `<|im_start|>assistant\n`, special `<think>` — and no `</think>`,
   because thinking is on.

Reply side. Suppose the vocabulary has one literal token per control tag
(found by `scan_control_ids`), and the model writes, in order:

- text token `Let me think` — state is `Reasoning`, so
  `Event::Reasoning("Let me think")`;
- the `</think>` control token — `control` moves the state to `Content`,
  no event;
- text token `The time` — `Event::Text("The time")`;
- the `<tool_call>` control token at a line start — state is `Content` and
  `think_open` is false, so `open_call` starts a call directly;
- text token `<function=get_time>\n` — in `Call` state it goes to the body;
  the scan's `Name` state finds the tag, emits
  `ToolStart { name: "get_time", id: "call_..." }` (random hex) and
  `ToolArgs("{")`;
- text token `</function>\n` — `Between` skips the whitespace, sees the
  function close, emits `ToolArgs("}")`, scan is `Done`;
- the `</tool_call>` control token — `end_call` runs the final scan, then
  `parse_tool_call` parses the body: name `get_time`, no parameters, so
  `Event::ToolCall { name: "get_time", arguments: {} }`. State back to
  `Content`, `lead` set for the next text.

The caller sees, in order: reasoning, text, then the announced call with
its arguments. The three kinds never mix in one event.

## The decisions behind it

Only the ones the code comments explain:

- `skip_thought` is this crate's own field, not Basalt's
  (`engine-prompt/lib.rs`): it keeps the effort line the request's effort
  would have had and closes the think block, so the conversation's prompt
  cache still matches and the answer is plain text from its first token.
- The deviations from Basalt are listed in `engine-prompt/lib.rs`: images
  in system/assistant messages error, video/audio/document parts error
  (Basalt renders or drops them), `stable_tool_order` is skipped (a
  reordered set renders as sent), `preserve_reasoning` is validated but
  ignored, errors are plain message strings (the oracle prefixes
  "ValueError: "), only ASCII digits count as numeric effort keys.
- The effort instruction is always the first system message, so
  `tools_target` is always 0; a zero-text cache anchor must not introduce a
  separator; Basalt keeps empty segments for cache flags but the oracle
  filters them, so this crate never pushes text-less segments; a tool call
  body is one data segment so its token ids match continuous tokenization
  (`encoder.rs`).
- Image sources are collected while the prompt renders, not taken from the
  body afterwards, because tool results may be reordered
  (`engine-prompt/lib.rs`, `encoder.rs`).
- Held UTF-8 bytes flush as one U+FFFD at a control token, never at
  `finish`: Basalt has no final decode, so they are lost
  (`engine-reply/lib.rs`).
- Pending-window marks never enter the buffer; only the line/fence state
  gates the window (`engine-reply/lib.rs`).
- The appended call-close tag must never lend its `>` to a name: Basalt
  appends it as a single non-`>` mark (`engine-reply/lib.rs`).
- `decode_param`: Basalt's type checks never change the outcome, so a
  parsed value is kept whatever its type (`engine-reply/lib.rs`).
- A fence left open by the thinking closes only on the answer's own lines
  (`Tracker`, `engine-reply/lib.rs`).

## What can go wrong, and what the code does then

Prompt side — every bad field is an `Err` with the same message Basalt's
ValueError would carry; nothing panics on request data:

- body not an object: "request body must be an object";
- a message without a role, or with a role the encoder does not know: "each
  message must have a string role", then "unsupported message role: ...";
- content of the wrong kind, or a non-string part text, or a
  `reasoning_content` that is not a string: the matching error;
- image/video/audio/document parts: the matching "not allowed"/"not
  supported" error (images in system/assistant included);
- a tool call or tool without a name, or `parameters` not an object: the
  matching error naming the tool and the JSON type;
- an unknown effort spelling: "unknown reasoning effort ...: use none, low,
  medium, high or max"; an off/level conflict: "conflict thinking settings";
- `preserve_reasoning` not boolean: its own error.

Reply side:

- a vocabulary without one of the four control tags:
  `ReplyError::MissingControlTag` at `new`; a tool schema using
  `oneOf`/`anyOf`/`allOf`/`$ref`: `ReplyError::ForbiddenSchema` at `new`;
- a token id outside the vocabulary: `push` produces no event, nothing
  breaks; invalid UTF-8 in a token: one U+FFFD character replaces the bad
  bytes and the scan continues from the next byte;
- a tool call body that does not parse: it is emitted as tagged text
  (`<tool_call>` + body + `</tool_call>`), so the model's words are not
  lost; at `finish`, an announced name with a function close still yields a
  call with empty arguments;
- a reply cut by the token limit (`capped`): an announced-but-unfinished
  call is dropped, an unannounced one is dropped too, pending rests become
  text;
- held UTF-8 bytes at `finish`: never flushed, they are lost (Basalt does
  the same).