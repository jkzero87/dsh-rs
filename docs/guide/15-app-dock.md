# Chapter 15 — The dock and its gauges: where each number comes from and how the needle moves

Sources read for this chapter: `app/src/strip.rs` (1,309 lines),
`app/src/strip/pair.rs`, `app/src/strip/context_detail.rs`,
`app/src/strip/speed.rs`, `app/src/strip/title_task.rs`,
`app/src/gauge.rs` (629 lines), `app/src/needle_motion.rs` (325 lines),
`app/src/pulse.rs` (574 lines), plus `app/src/state/numbers.rs` and the
needle constants in `app/src/main.rs`, read on 2026-12-31.

## What this part is for

- The dock is the strip at the bottom of the chat window: it shows the
  session's context use and its output speed, cell by cell.
- `strip.rs` builds the cells and their bars; `speed.rs` builds the wide
  dock's gauge row; `gauge.rs` holds the dial's geometry and its needle.
- `needle_motion.rs` runs the needle loop: the spring that moves the
  needle, its target, the number under it and the ignition sweep.
- `pulse.rs` is the lamp: one light that says whether the work is alive.

## The big picture

The dock sits below the composer rows, at the bottom of the chat column.
`ChatView::status_strip` (strip.rs:731) decides what the dock shows: one
muted line for an empty, connecting or stopped session; otherwise two
parts, CONTEXT at the left and SPEED at the right. The caller in main.rs
(around line 1947) measures the dock's room, sets `dock_narrow` when it
is under 700 px, and places the two parts.

```
 ChatView::render (main.rs)
   |  measures dock room -> dock_narrow (< 700 px)
   v
 ChatView::status_strip (strip.rs)
   |  status_text; clones session numbers out of ChatState
   |  CONTEXT: context_percent / context_use / context_parts -> cell
   |  SPEED:   tok_per_s / avg_tok_per_s / cache_percent / step_rates
   |           + needle (needle_motion.rs) + lamp (pulse.rs)
   +-> StripParts::Line   (one muted line)
   +-> StripParts::Cells  { context, speed }  -> placed by the dock
         |
         narrow dock:  CONTEXT cell + SPEED cell side by side
         wide dock:    CONTEXT part (left column)
                       + speed_gauge_row (speed.rs): gauge + column
         |
         gauge (gauge.rs): face image, needle polygon, number, odometer
         needle loop (needle_motion.rs): 16 ms ticks advance the spring
```

The numbers themselves come from `ChatState` (chapter 13) — the dock only
reads them and draws them. The needle is the one value the dock computes
itself: a spring that follows the session's live rate.

## How it works, step by step

1. `ChatView::render` in main.rs measures the dock room: the window width
   minus the sidebar and an open file panel. Under 700 px it sets
   `dock_narrow = true` and stores it on the view (`self.dock_narrow`),
   because the needle loop reads it too (needle_motion.rs:70).
2. `status_strip` first computes `status_text()` (strip.rs:680):
   "connecting…", "server stopped", "waiting for your approval",
   "compacting", "running" or "idle", from the active chat's status and
   error. An empty session that is initialized, idle, without error and
   without a waiting approval returns `None` — the dock hides entirely.
3. For an empty session the function returns `StripParts::Line`: the
   status text in one muted row, probed under the key "footer" (the same
   key the old footer used, so the layout tests find the strip where they
   found the footer).
4. With messages it clones twelve values out of the active chat's state:
   `context_tokens`, `context_parts`, `cache_percent`, `tok_per_s`, the
   average, `tokens_read/written/cached`, `step_rates`, the running flag
   and the context history/largest lists. Everything downstream is pure
   drawing from these.
5. The CONTEXT value comes from `state::context_percent`
   (numbers.rs:54): `tokens * 100 / window`, integer division, and a flag
   `percent >= 80` that turns the value amber. The window is the one the
   session's last `context/parts` event carried (`parts.window`), or the
   constant `CONTEXT_WINDOW` = 131,072 (main.rs:177) before the first one.
6. During a two-agent turn the CONTEXT value switches to "A 34% · B 21%",
   from `ChatState::open_agent_context_tokens()`; the letters draw in the
   agents' needle colours through `pair_join_row` (strip/pair.rs:9).
7. The CONTEXT muted line comes from `state::context_use` (numbers.rs:83):
   "46K of 131K · 61K until it compacts", or "· compacts next" at or over
   the summarize point. `short_number` (numbers.rs:36) formats the token
   counts: plain below 1000, whole thousands below a million, one decimal
   above it.
8. The CONTEXT bar: with `context_parts` it is `StripBar::Parts` —
   `strip_parts_bar` (strip.rs:446) draws one segment per kind of content
   (`strip_kinds`, strip.rs:397: files, thinking, actions, yours, notes,
   rules), each as wide as `tokens / window` clamped to the bar, plus the
   amber mark at `compact_at / window`, absolutely placed 2 px wide over
   the full 16 px row. Without parts it keeps a single gradient fill at
   the context use (`StripBar::Fill`, strip.rs:364).
9. Clicking the CONTEXT cell toggles `context_detail_open` through a weak
   handle of the view (strip.rs:1020); when open, `context_detail_block`
   (strip/context_detail.rs:18) sits above the cell, capped at 40% of the
   window height.
10. The SPEED cell: the value is `tok_per_s` as "{rate} tok/s" or a dash;
    the detail row comes from `state::speed_detail` (numbers.rs:67):
    "avg 180 · cache 97%" at the left, "1.1M written" at the right. The
    read and cached totals ("1.5M read · 38.5M more came from the cache")
    live only in the tooltip, via `state::tokens_tooltip`.
11. The narrow dock draws the SPEED cell with `strip_cell` and a column
    chart of `step_rates` (`strip_columns_chart`, strip.rs:583): always 30
    equal slots filled from the right, each column scaled to the maximum
    rate with a 0.06 floor, the newest in the cell colour and the older
    ones a dimmer purple.
12. The wide dock calls `speed_gauge_row` (strip/speed.rs:41) instead: a
    420 px row with the 200 px gauge at the left and a column with the
    label, the avg and cache rows, the caption and a 38 px chart. It
    passes the needle's `x`, the number, the tremble amplitude and time.
13. The lamp: `pulse_state()` (pulse_loop.rs) turns the last
    `session/pulse` answer, its age, the model server's state and the
    approval wait into one `LampState` through `pulse::lamp_state`
    (pulse.rs:137); `lamp_element` (pulse.rs:312) draws it. The lamp asks
    every `PULSE_INTERVAL` = 2 s while a turn runs, one request at a time.
14. The needle itself: `ChatView::render` and the needle loop push the
    drawn values to `NeedleView`, the sibling view, when `needle_on_top`
    (needle_motion.rs:314) says nothing can cover the dial; otherwise the
    gauge draws the needle layers inside its own box
    (`needle_layers: bool`).
15. The dock returns `StripParts::Cells { context, speed }`; the caller
    places them: the wide dock puts the CONTEXT part in the left column
    and the SPEED cell at the right, full height; the narrow dock keeps
    the two side by side at the bottom.

## The important types and functions

- `StripParts` (strip.rs:63) — what `status_strip` hands to the caller:
  `Line` for the one-line states, `Cells { context, speed }` for a
  session with messages.
- `StripBar` (strip.rs:77) — the bar a cell's row 2 draws: `Fill`
  (single fill or gradient), `Parts` (the stacked context bar) or
  `Columns` (the SPEED chart).
- `strip_cell` (strip.rs:168) — one dock cell: three rows at fixed
  heights — label + muted detail + value on one baseline (`row1_baseline`,
  strip.rs:117, meets the baselines by hand because GPUI's flex layout
  never reports one), the bar row, and the detail/legend row.
- `strip_kinds` (strip.rs:397) — the six kinds of context content in one
  place; the parts bar, the legend and the detail rows all read it.
- `state::context_percent` / `context_use` / `speed_detail` /
  `tokens_tooltip` / `short_number` (state/numbers.rs) — the pure number
  formats every cell reads.
- `Needle` / `NeedleMode` (gauge.rs:54, 63) — the spring: position `x`
  and speed `v`; the mode picks the figures.
- `Needle::advance` (gauge.rs:86) — integrates toward `target` over the
  elapsed time, at most 50 ms per call, in sub-steps of 1/240 s, so the
  motion looks the same at 60, 145 and 165 Hz.
- `needle_angle` (gauge.rs:17) — `-135 + 270 * clamp(rate, 0, 400) / 400`
  degrees: rate 0 rests at the dial's 0 mark (lower left), 200 points up,
  400 at +135.
- `tremble` / `tremble_amplitude` (gauge.rs:115, 123) — the drawing-only
  wobble while the model writes: 1.6 tok/s amplitude, never added to `x`.
- `gauge` (gauge.rs:231) — the 200 x 200 element: dial face image,
  average mark, needle polygon(s), the number, the six-digit odometer
  (`odometer_text`, gauge.rs:140) and the hub cap, all absolutely placed.
- `ensure_needle_loop` / `needle_tick` (needle_motion.rs:16, 46) — the
  16 ms loop (`NEEDLE_TICK`, main.rs:155) that advances the needle and
  notifies; a generation guard keeps at most one loop alive.
- `needle_target` (needle_motion.rs:172) — the sweep while it runs, else
  the live rate, else 0. A live rate that arrives during the sweep ends
  it; so does its 1.2 s (`SWEEP_DURATION`, main.rs:162).
- `refresh_needle` / `refresh_needle_number` (needle_motion.rs:233, 253)
  — the entry points from session events: the loop starts when a turn
  starts, when the target moves or with the sweep; the number is
  throttled to 200 ms (`NEEDLE_NUMBER_INTERVAL`).
- `pulse::lamp_state` (pulse.rs:137) — the pure lamp function; order
  settles clashes: engine died beats everything, then Idle, then the
  transport (stale answer over `PULSE_STALE` = 6 s, worker dead), then
  approval wait, then the model phase's three reasons.
- `pulse::PulseAnswer::parse` (pulse.rs:46) — a frame that lacks the
  fields is no answer at all: `None` leaves the last answer in place.
- `speed_gauge_row` (strip/speed.rs:41) — the wide dock's SPEED cell:
  gauge, label, avg/cache rows (or the NOW column during a pair turn),
  the caption and chart (or the lamp's one-line sentence), the lamp and
  the phase time in the corners.
- `pair_now_column` / `pair_context_cell` (strip/pair.rs:557, 49) — the
  two-agent turn's NOW column and the CONTEXT cell with one row per agent.

## One real example, start to end

The session is running, one agent, deltas streaming. A delta arrives with
N characters; `ChatState` pushes it into `live_window` (a list of
(instant, characters)) and `sync.rs` calls `refresh_needle`
(server_events/sync.rs:107).

1. `refresh_needle` computes the target with `needle_target`: no sweep,
   so `chat.state.live_rate(now)` — the window's characters over the last
   1000 ms, times `tokens_per_char()` (learned from finished steps, 0.28
   until one finishes), over the span's seconds. With 1,200 characters in
   a 1 s window at ratio 0.28 that is 336 tok/s. The target moved, the
   loop is dead, a turn runs: `ensure_needle_loop` starts it.
2. Every 16 ms `needle_tick` wakes: mode is `Writing` (a live rate
   exists), W = 5.0, Z = 0.95. It integrates `v += (W²(target − x) −
   2ZWv)h; x += vh` in 1/240 s sub-steps. The spring climbs toward 336;
   the gauge tests pin its shape (reaches 198 of 220 at about 0.73 s,
   peaks under 222, settles on the target).
3. `refresh_needle_number` (throttled to 200 ms) sets the number to the
   real rate: 336. `gauge()` draws it at baseline y = 130 with
   `text_baseline` (gauge.rs:159), which takes the descent's absolute
   value because gpui reports a negative descent for the dock's fonts.
4. The needle angle: `needle_angle(336 + tremble)` — the tremble (1.6
   amplitude, 3.1 and 7.3 Hz sines) is added only when drawing, never to
   `x`. The polygon `NEEDLE_POLYGON` rotates through `rotated_polygon`
   and `fill_polygon` paints it through `window.paint_path` on a canvas.
5. The odometer: `tokens_written` 345,678 → `odometer_text` "345678",
   the first three digits in cyan (`is_thousands_digit`).
6. The stream pauses 700 ms: `live_rate` returns `None`. The next tick
   picks mode `Rest` (W = 1.9): the needle falls to 0, the number follows
   `x` rounded down to 0. When it is still (`|target − x| < 0.3`,
   `|v| < 0.5`, no live rate, no sweep) the loop sets `x = target,
   v = 0`, clears `needle_loop_alive` and exits.
7. Meanwhile the lamp: every 2 s the view asks `session/pulse`; the
   engine answers `{"running": true, "phase": "model", ...}`; `lamp_state`
   with a fresh answer, the server `Up` and no approval wait returns
   `Alive`; `lamp_element` draws the fuchsia LED with the beat glow for
   600 ms (`PULSE_GLOW`) after the answer, then back to base.

## The decisions behind it

The code comments give these reasons:

- Sub-steps of 1/240 s in `advance`: so the motion looks the same at 60,
  145 and 165 Hz (gauge.rs:50-53); a test pins that 16 ms and 6 ms frames
  end on the same value.
- The number changes at most 5 times a second (`NEEDLE_NUMBER_INTERVAL`):
  comments at needle_motion.rs:249-250; without one, the digits would
  flicker at the frame rate.
- The tremble is added only when drawing, never to `x`
  (gauge.rs:110-114): the spring's state stays honest; at its most (1.6)
  it never moves the drawn value more than 1.6.
- Under 0 the needle bounces: `x = 0, v = -0.25*v` (gauge.rs:98-104) —
  the comment states the figure, not why beyond the bounce.
- `lamp_state`'s order (pulse.rs:128-136): the engine's death beats every
  answer; a session that does not run is Idle; a lamp that cannot be
  verified says Dead; the approval wait; then the model phase's reasons.
  `age` is `None` before the first ask: the lamp stays Alive until the
  first silence proves otherwise.
- No new animation loop for the beat (pulse.rs:12-14): the beat is two
  redraws per answer — one when it arrives, one 600 ms later.
- The lamp's red for Dead/Failed is the gauge's needle red, because
  `nn_diff_del_fg` is "a salmon too close to the fuchsia to tell apart at
  15 px" (pulse.rs:317-318); the white "!" inside so Dead and Failed are
  not only a colour (pulse.rs:358).
- The baselines: GPUI's flex layout never reports a text baseline, so
  cells meet them by hand (strip.rs:106-116), and `text_baseline` uses
  the descent's absolute value because gpui reports a negative descent
  for the dock's fonts (gauge.rs:154-158).
- The loop exits itself when still and starts again from the next delta,
  so "no loop is left alive while the needle is still"
  (needle_motion.rs:12-15).
- The narrow dock keeps `x = target`, no spring (needle_motion.rs:68-74):
  the comments say the narrow dock keeps no motion.

## What can go wrong, and what the code does then

- No session, or an idle empty one: `status_strip` returns `None` or
  `Line`; no cells draw.
- No usage sample yet (`context_tokens` = None): the CONTEXT value reads
  a dash ("—"), `context_percent` returns `None`, and the bar falls back
  to `Fill` at 0.0 with the cyan→magenta gradient.
- `context_parts` missing (an old session, or one just summarized): the
  single-fill bar instead of the stacked bar, no legend.
- A rate under 20 tokens or under 200 ms: `tok_rate`/`avg_rate`
  (numbers.rs:7, 23) return `None` — a short blip never puts a noisy
  number in the dock; the average reads a dash until the first real step.
- The stream paused (last delta older than 600 ms): `live_rate` returns
  `None`; the needle rests at 0 and the number falls with it; the lamp
  keeps its own verdict from the last answer's age.
- A pulse frame that lacks fields: `parse` returns `None`, and the last
  answer stays in place (pulse.rs:44-45); after 6 s without an answer the
  lamp goes Dead(NoAnswer) — over `PULSE_STALE`, exactly 6 s is still
  Alive (pulse.rs test at line 506).
- The model phase silent over `MODEL_SILENT_MS` (120 s): Dead(ModelSilent),
  the sentence "The model has been silent for {secs} s".
- A tool call is never silent: the quiet cap is the model phase's only
  (pulse.rs test at line 566).
- The engine process died: `lamp_state` returns Dead(EngineDied) whatever
  the answer said, and the same sentence goes to the desktop (pulse.rs:8-10).
- The last turn ended with an error: LampState::Failed, red with "!", the
  sentence carries the transcript's own first error line
  (`failed_error_line`), and no second notification goes out (pulse.rs:75-80).
- Two loops could notify at once: `needle_generation` is bumped on every
  start; a superseded loop exits at its next wake (needle_motion.rs:47-50).
- A frame gap: `advance` clamps the elapsed time to 50 ms per call, and
  `needle_last` uses `checked_duration_since`, so a clock going backwards
  cannot push the spring.
- Anything can cover the dial: `needle_on_top` turns the sibling off and
  the gauge draws the needle layers itself (needle_motion.rs:305-323
  lists every coverer: settings, row tooltip, context detail, file panel,
  popup).
- The gauge's probe marker: `gauge-needle` is written only while this
  gauge draws the needle layers, removed otherwise, so the tests can tell
  the two ways apart (gauge.rs:406-423).

Not clear in the code read: why `SWEEP_PEAK` is exactly 400 (the dial's
full scale) — the comments call it the sweep's peak without a reason.
The `yinyang` angle advanced inside `needle_tick` belongs to chapter 16's
material (the title bar), not the dock.