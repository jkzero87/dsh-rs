# Chapter 14 — The chat on screen: messages, tool calls and the box to write

Sources read for this chapter: `app/src/transcript.rs` (1,152 lines),
`app/src/transcript/rows.rs` (394 lines),
`app/src/transcript/agent_steps.rs` (252 lines),
`app/src/composer.rs` (1,481 lines), `app/src/composer_input.rs` (277
lines), `app/src/composer/attachment_cards.rs` (148 lines),
`app/src/composer/popup_view.rs` (119 lines),
`app/src/composer/task_cards.rs` (482 lines), and the row wrapper in
`app/src/main.rs` (lines 1634-1703), read on 2026-12-31.

## What this part is for

- The transcript draws the conversation: one row per item of the list the
  state holds (chapter 13) — user bubbles, reasoning, assistant text, tool
  calls, approvals, file-change cards, agent steps.
- The composer draws the box to write in: the text box, the popup for
  `@` and `/`, the attachment cards, the task line and the controls row.
- Every row is pure drawing: it reads the state through an address and
  turns clicks back into small state actions plus `cx.notify()`.
- The same row functions draw in the main chat and inside an agent step;
  only the address changes.
- Nothing here parses the wire; that is the state's job (chapter 13).

## The big picture

Two hosts ask for the drawing. `ChatView::render` in `main.rs` builds the
window: a `MessageScroller` (a list that only draws the visible rows) for
the transcript, and one composer below it — the start card when the session
is empty, the bottom dock when it has messages.

```
 ChatView::render (main.rs)
   |
   +-- MessageScroller "conversation", one closure per index
   |     wrapper: top margin from row_gap, centred column
   |     (max_w = current_reading_width), probe "row-column"
   |       v
   |     render_item(index) -> render_row(RowAddr::Main(index))
   |       row_mark(index): Normal / ClosedRunHead / OpenRunHead / Hidden
   |       render_item_body_addr: one arm per ItemKind
   |         User, Reasoning, AssistantText, ToolCall, Notice,
   |         Approval, FileChanges, AgentStep
   |       (rows.rs: reasoning, text, tool; agent_steps.rs: steps)
   |
   +-- composer host
         empty session: composer_card (start card skin)
         with messages: composer_rows(..., dock = true)
           task_section (task_cards.rs), text row, controls row
           queue_card above when the session has queued messages
```

The row functions take a `RowAddr`: `Main(index)` for the main list or
`Step { step, inner }` for a row inside an agent step. The data is read
through the address (`row_item`, `row_text_state`), so the same row draws
the same way in both places — the comment in `rows.rs` lines 6-8 says
exactly this.

## How it works, step by step

**1. The scroller asks for one row.** For each visible index the closure in
`main.rs` (lines 1642-1692) upgrades the weak reference to the view, reads
it with `read_with` (the borrow ends before the element tree escapes), and
wraps `render_item(index)` in a div that carries the top margin from
`row_gap` and the centred reading column. Hidden rows get gap 0 — the
comment (lines 1652-1653) says hidden members of a grouped run draw nothing
and take no gap.

**2. `row_mark` decides what the index draws.** `render_item` calls
`render_row`, which first asks `row_mark(index)`. That function groups the
items into step runs with `agent_step_runs(&state.items, turn_active)`
(from `state/step_runs.rs`): a run is a block of consecutive tool and
reasoning rows. The run's open state lives on the state, keyed by the run's
start, so it survives new messages (comment, lines 80-84). The head of a
closed run draws only the fold line; the head of an open run draws the fold
line plus the row; other members draw nothing (`Hidden`). Two-agent turns
hide the earlier step's row too — the comment (lines 106-110) says the pair
draws in the row of the later one, so the earlier row draws nothing.

**3. The fold line toggles a run.** `step_run_fold_line` draws the ▸/▾
marker box and the run's text in muted ink with a pointer cursor. The click
calls `toggle_step_run_addr(addr)`, which forwards to the state
(`toggle_step_run` in the main list, or into the step's inner list) and
then `cx.notify()` — a redraw request.

**4. Each item kind draws in its own arm.** `render_item_body_addr` reads
the item through the address and matches on `item.kind`:

- `User`: the text splits with `attachments::split` — attachments draw as
  cards above the remaining text (image a thumbnail capped at 360x240, file
  a `file_chip`); the stored text never changes. The bubble is capped at
  85% of the column (`relative(0.85)`), right-aligned by the row's
  `justify_end`. `user_message_text` paints every `@` mention cyan through
  `mentions::mention_ranges`. A "Go back" button shows when the message
  names a turn and no turn runs; it is `invisible` until the mouse is over
  the row, so the row height never changes (comment, lines 287-292).
- `Reasoning` (rows.rs): one muted line, `first_line_preview(&item.text,
  90)` cut with an ellipsis; a click calls `toggle_reasoning_addr`; open,
  the full text draws under it.
- `AssistantText` (rows.rs): a `TextView` built from the row's markdown
  state (`row_text_state`), selectable, with stream fade, `text_view_style()`
  and a 1.55-rem line height. Main-only extras: the ASK question and answer
  buttons (`ask::split_ask`, drawn while no turn runs and no user message
  follows) and the review report's "Fix" button.
- `ToolCall` (rows.rs): the marker comes from the tool status — `⋯`
  running, `✓` ok, `✗` failed; a ran bash call with a `result_note` also
  reads `✗` (comment, lines 276-279). Background rows take the marker and
  text from their job. The argument is one line with an ellipsis; when the
  call names a file, the argument is clickable and opens the file beside
  the chat (`open_file`), the click finding the line inside itself.
- `Notice`: one muted line.
- `Approval`: pending — an amber card with the full escaped command in a
  scrollable monospace block, the details, folder, access, the model's
  justification, the rule sentence, and the Deny / Allow-for-this-task /
  Allow-once buttons; answered — one muted line, `Approval {verdict} ·
  {tool}` (lines 389-401).
- `FileChanges`: folded by default to one header, `N files changed +A -R`,
  with a "Review" button whose click stops propagation so the card does not
  fold; open — one row per file, and one diff at a time under the open
  file (`toggle_diff_file`, comment lines 984-987: one diff at a time, so
  scrolling a large diff stays cheap).
- `AgentStep`: the step's line — marker, `Agent A` in the agent colour,
  the word, the title, and `⋯` or the duration — plus, when open, the
  inner rows under a thin left border in the agent's colour.

**5. Inner rows use the shared functions.** `render_agent_step` loops from
`inner_window_start` over the inner items, skipping `Hidden` rows, and
calls `render_row(RowAddr::Step { .. })`. A running step shows only its
last rows; the rest sit behind an "N earlier rows" line that calls
`toggle_agent_show_all`. Opening a step makes the inner markdown states
then, not all at once at load (`ensure_agent_text_states`, comment lines
202-204).

**6. A pair draws in one row.** `render_agent_pair` asks
`pair_side_by_side(current_reading_width())`: wide, two equal halves side
by side (`flex_1`, `min_w_0`, `overflow_hidden`), A on the left; narrow,
stacked. Each half is the step's own `render_agent_step`, unchanged, so a
long line clips inside its half.

**7. The composer builds its rows.** `composer_rows` returns three
elements: the task line (`task_section`), the text row and the controls
row. In the dock the Send/Stop button stands at the right end of the text
row; the start card keeps it in the controls row (comment, lines 1249-1253).

**8. The text box reacts to typing.** `on_text_changed` (composer_input.rs)
asks `popup::detect_popup` what the caret sits in: a `@` token opens the
file list — a new query goes out as a `files/list` request and the rows
stay as they are only for the same query; a leading `/` opens the command
list, filtered locally; anything else closes the popup. Tab, Up, Down and
Escape are captured on the text box's wrapper while the popup is open, so
they move the selection, accept a row or close it and never reach the box
(comment, lines 887-895). `accept_popup` inserts a plain `@path` (a
directory keeps the list open inside it, a file adds a space) or
`/name ` — `replace_token` replaces silently, so the popup is refreshed by
hand.

**9. Send reads the stored form.** The Send button's click calls
`composer_stored` — the box's text with the attachments' markers joined by
`attachments::join` — and then `send`. While a turn runs and the box has
text, a "Send now" button joins the running task at its next step instead.

## The important types and functions

- `RowMark` (transcript.rs) — what an index draws: `Normal`,
  `ClosedRunHead`, `OpenRunHead`, `Hidden`.
- `RowAddr` (transcript.rs) — where a row lives: `Main(index)` or
  `Step { step, inner }`; shared by the row functions and the toggles.
- `ChatView::render_item` / `render_row` (transcript.rs) — the entry of
  one row: mark first, then body or fold line.
- `row_mark` / `row_mark_in` / `inner_row_mark` (transcript.rs) — the mark
  of a main index, any index in a list, an inner index; `turn_active` is
  the turn running for a main list, the step running for an inner list.
- `render_item_body_addr` (transcript.rs) — the one arm per `ItemKind`;
  inner rows accept only reasoning, text, tool calls and notices.
- `render_reasoning_row`, `render_text_row`, `render_tool_row`
  (transcript/rows.rs) — the shared rows; the text row's ASK and Fix
  extras belong to the main chat only.
- `render_agent_step`, `render_agent_pair` (transcript/agent_steps.rs) —
  one step's line and inner block, and the two-agent paired row.
- `toggle_reasoning_addr`, `toggle_step_run_addr`, `toggle_changes_card`,
  `toggle_diff_file`, `toggle_agent_step`, `toggle_agent_show_all`
  (transcript.rs, agent_steps.rs) — the click handlers: each flips one
  piece of state and notifies.
- `row_gap` (transcript.rs) — spacing defined once: 24 px before a user
  message, 16 px around assistant text, 4 px between tool and reasoning
  rows.
- `first_line_preview` (transcript.rs) — first non-empty line, cut with
  `…`; used by the reasoning row and the queue rows.
- `text_view_style` (transcript.rs) — the assistant text's style: monospace
  13 px code, paragraph gap, table colours, all through the kit's
  `TextViewStyle`, never by patching the kit.
- `diff_block` (transcript.rs) — one file's diff: `+` green, `-` red,
  everything else neutral; a binary file says so.
- `user_message_text` / `mention_span` (transcript.rs) — the bubble's text
  with `@` mentions in cyan.
- `composer_rows` (composer.rs) — the three rows of both composer hosts;
  also the chip budget: the fixed chrome (`ROW_CHIP_PAD_X`,
  `ROW_CHIP_CARET`, `ROW_LED`, `ROW_GAPS`) against the shaped widths of the
  names, the folder shrinking to `…` first, then the model name.
- `folder_and_effort_controls` (composer.rs) — the four chips: folder
  (a button while the session has no messages, a label after), effort,
  permission (Ask/Auto), agents (1/2, dimmed while a task runs).
- `composer_card` (composer.rs) — the start card's skin: focus edge and
  glow, shadow, radius 16.
- `led` / `model_status_dot` (composer.rs) — the lit LED of the model
  control, shared with the SPEED cell's lamp; `GLOW_BASE` and `GLOW_BEAT`
  scale its glow.
- `on_text_changed`, `request_file_list`, `accept_popup`, `replace_token`,
  `popup_close`, `popup_move` (composer_input.rs) — the popup's life:
  detect, ask, accept, move, close.
- `composer_stored` / `set_composer_stored` (composer_input.rs) — join and
  split the stored form (text + attachment markers).
- `add_paths`, `image_attached`, `attach_files_prompt`, `attach_notice`
  (composer_input.rs) — drops and the "+" button become attachments;
  duplicates skipped by path and by image bytes.
- `popup_element`, `popup_label` (composer/popup_view.rs) — the popup
  above the box: matched letters in cyan, detail at the right edge, the
  selected row with the accent wash.
- `attachment_card`, `attachment_thumb`, `file_chip`, `save_pasted_image`,
  `PathTooltip` (composer/attachment_cards.rs) — the shared attachment
  looks and the pasted-image save (0600 file, `create_new` loop).
- `task_section`, `queue_card` (composer/task_cards.rs) — the task line
  (count, bar, fold per session, agent letter and piece time) and the
  queue card (at most three rows high, then it scrolls inside).

## One real example, from start to end

Juan pastes a screenshot with Ctrl+V and types "what is this?".

1. The paste hits the text box wrapper's captured `InputPaste` handler
   (composer.rs lines 985-1039): it finds the clipboard image, calls
   `save_pasted_image`, which writes `<stamp>-1.png` in the images folder
   (0600, never overwriting), and pushes `Attachment::Image(path)` on the
   view. No marker enters the text box — the box stays clean.
2. The redraw shows the attachment card: `attachment_card` draws the 64 px
   thumbnail with a ✕ that removes only that one (`remove_attachment`).
3. Juan types "what is this?" and presses Enter. The view's subscription
   calls `send` with `composer_stored(cx)` — the text joined with the
   attachment's marker (`attachments::join`).
4. The state gains a `User` item whose text is that stored form
   (chapter 13). The scroller draws its row.
5. `render_item_body_addr`'s `User` arm calls `attachments::split` on the
   stored text: the marker comes off, the image draws as a thumbnail
   (max 360x240) above the remaining text.
6. `user_message_text` finds no `@` ranges, so "what is this?" draws as
   one ink run inside the bubble — card, magenta left bar, glow, right
   against the column's edge.
7. Nothing in the box changes: the markers never show there, and the
   stored item text stays whole (comment, lines 232-235).

## The decisions the comments explain

- **One list row per item keeps the indices.** `RowMark`'s doc (lines 6-8):
  a closed run's head draws the fold line, its other members draw nothing
  and take no gap.
- **GPUI has no per-side border colour**, so the bubble's magenta left bar
  is a child strip with the bubble's rounded left corners (lines 329-333).
- **"Go back" is `invisible`, not absent** — it keeps its space, so the
  row's height never changes on hover (lines 287-292).
- **The ▸/▾ markers are fixed-width MONO boxes** because Dosis lacks the
  glyphs (rows.rs lines 57-59, composer.rs line 685).
- **The centred cursor is the textarea's left padding**, not an alignment:
  the kit's `set_text_align` does nothing on a multi-line Textarea
  (composer.rs lines 786-794). A value with a line break falls back to the
  card's own padding.
- **The chip budget asks for one more frame only when the measured width
  differs from the used one** (composer.rs lines 1219-1224): a still row
  never redraws.
- **The registry scroller's 32 px bottom padding is overridden per side**
  (`main.rs` lines 1695-1702), because it produced the ~36 px gaps Juan
  saw; the 4 px top margin carries the spacing instead.
- **One diff at a time per file-changes card**, so scrolling a large diff
  stays cheap (lines 984-987).

## What can go wrong, and what the code does then

- **The view is gone when a click fires.** Every handler upgrades the
  `WeakEntity` first; if the upgrade fails it returns — no crash, no draw.
- **Data missing.** `active_chat()` returns `None`, or the item is not
  there, or `item.approval`/`item.changes` is `None`: the row returns an
  empty div. Inner rows never draw main-only kinds (lines 210-220).
- **A range off a char boundary.** Bubble spans and popup labels slice
  through `str::get`, which returns `None` off a boundary; the span is
  skipped, never a panic (popup_view.rs lines 74-76 say so).
- **The first frame has no probe yet**: the names draw full until the row's
  width lands (composer.rs lines 538-539).
- **A pasted image with no images folder, or an error writing it**: a
  muted notice above the composer (`attach_notice`), the paste dropped.
- **The same image dropped twice**: `image_attached` compares bytes and
  the second drop adds once; the same path twice is skipped by path.
- **A path a marker cannot hold** (a quote or a control character): the
  notice "the path cannot go in a marker"; the `@` mention likewise —
  `format_file_mention` returning `None` leaves the popup as it is.
- **A `files/list` answer for a query that moved on**: it is routed by its
  id and dropped (`request_file_list`'s comment, composer_input.rs lines
  40-42).
- **A binary file in a changes card**: `diff_block` says "(binary file —
  no diff)"; an empty diff draws nothing. The server caps each diff at 400
  lines, so the block is bounded (lines 1060-1064).
- **A cut file list**: `files_cut` / `total_cut` draw one plain note line
  saying what was cut (lines 894-916).