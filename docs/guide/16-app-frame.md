# Chapter 16 — The sidebar and the title bar

## What this part is for

The sidebar is the left column of the app window: the brand sign, the New
session button, a search field and the list of all sessions, each one a card.
The title bar is the strip across the top: the settings button, the brand
name, the project folder and its git state, the badges, the graphics-card
cells (or the yin-yang sign when there are two cards), the task with its
seals, and the neon line under all of it. Both are built by `ChatView`, the
main app object. This chapter follows the session rows from `ChatView::rows`
into the sidebar list, and the background status reads into the title bar.

## The big picture

```
 ChatView::rows (one SessionRow per session)   ChatView fields
        |                                        title_status: Option<TitleStatus>
        | build_sidebar_items                    yinyang_angle: f32
        v                                        |
 SidebarItem model  --sync_sidebar_list-->  ListState (gpui)          |
        |                                |                             |
        v                                v                             |
 sidebar_row_element  (visible cards only)  sidebar_block              |
                                                              +--------+--------+
                                                              |                 |
                                              start_title_status (loop, 1 s)    |
                                                              |                 |
                                              git_status / gpu_cards /          |
                                              model_state / engine_apart        |
                                                              |                 |
                                                              v                 |
                                              title_status field  ---> title_bar_block
                                                              (GPU cells or yinyang_cell,
                                                              badges, task, neon line)
```

Everything on the left comes from `sidebar.rs` and its two modules
(`sidebar/groups.rs`, `sidebar/rows.rs`). Everything on the right comes from
`title_bar.rs`, `title_status.rs` and `yinyang.rs`.

## How it works, step by step

### The sidebar list

1. Each frame, `ChatView::sidebar_block` (`sidebar.rs:18`) runs when the
   sidebar is open (`self.sidebar`). It is one long element build: the
   frosted background, the brand sign, the New session button, the search
   field, the scrollable list, the drag handle.

2. First the frame computes the day facts. It reads the clock
   (`SystemTime::now()`), the local UTC offset (`local_utc_offset_secs`, read
   once from libc's `localtime_r` — no date crate in the app) and today's
   local day number (`local_day_number`). The server sends the rows newest
   first, so a group header is emitted the first time its group shows up.

3. Before the row loop it builds the time-left table. For every running
   row's id it calls `session_eta_text` and stores the result in a
   `HashMap<String, Option<String>>`. This happens before the loop because
   the estimate writes the session's freeze and needs `&mut self`, while
   the loop borrows `self.rows`. Each running row later reads its own
   estimate out of the table (correction 1b in the code).

4. `build_sidebar_items` (`sidebar.rs:458`) walks `self.rows` and builds the
   item model, a `Vec<SidebarItem>`:
   - a row that `row_visible` rejects is skipped (archived rows leave unless
     the "Archived (n)" toggle shows them; the search field's filter hides
     the rest — label and folder at once);
   - `sidebar_group(local_day_number(row.updated, tz_offset), today)` puts
     the row in Today, Yesterday, Last 7 days or Older;
   - when the group differs from the last one pushed, a `SidebarItem::Group`
     goes in first, then the `SidebarItem::Row { ix, key }` with the row's
     index and its `RowHeightKey`;
   - after the rows, the search hits (`conversation_hits`) go under an
     "In conversations" heading (`SidebarItem::HitsHeader` and
     `SidebarItem::Hit`), and a `SidebarItem::ArchivedToggle` closes the
     list when `archived_count() > 0`.

5. `sync_sidebar_list` (`sidebar.rs:506`) pushes the model into gpui's
   `ListState`. If the model equals what is stored, nothing happens. An
   empty old list resets; an empty new one splices everything out;
   otherwise the code finds the first and last index that differ and calls
   `splice(first..last+1, ...)`. The splice keeps the scroll anchor, so a
   refresh that reorders rows keeps the reading position. The model is
   stored in `self.sidebar_items`.

6. The list is virtualized: gpui's `list` builds only the visible items
   plus `SIDEBAR_LIST_OVERDRAW` (40 px, `sidebar/groups.rs:102`) past the
   edge. When the sidebar width changes by more than 0.5 px, the list is
   re-measured (`remeasure`), because a task row's title wraps to the
   width. A sentinel `-1` in `rendered_sidebar_width` makes the first frame
   count as a change.

7. The render closure runs per visible item. It upgrades a weak handle to
   the view, then matches the `SidebarItem`: a group draws `group_header`,
   a row computes its clock label and live data (`sidebar_live`) and calls
   `sidebar_row_element`, a hit draws `sidebar_hit_element`, the toggle
   draws `sidebar_archived_toggle`. Each wrapper carries the 8 px of side
   padding and, except the last item, 10 px of bottom spacing — the gaps
   the list no longer provides horizontally.

8. `sidebar_row_element` (`sidebar.rs:621`) builds one card: radius 10, a
   1 px edge, 12 px by 10 px padding. The colour reads the state: the open
   session and the running one carry the lit colours, the card waiting for
   approval wears the amber edge. The content has three kinds
   (`sidebar/rows.rs`): `task_row_children`, `running_row_children`,
   `quick_row_children`; a renaming row shows an input box instead. A
   running card adds a 5 px progress bar at its bottom, filled with the
   task fraction. Hover attaches only while the pointer is inside the
   window (`pointer_inside`), a click opens the session, a right click and
   the hover "⋯" button open the row menu.

### The status reads

9. `ChatView::start_title_status` (`main.rs:1287`) spawns one long task at
   startup. It wakes every second (`TICK_INTERVAL`) and asks
   `title_status::should_read` whether to read: at once when the window
   just became active; else when `TITLE_STATUS_INTERVAL` passed since the
   end of the last read and the window is active or any session runs.
   An inactive window with nothing running keeps its figures.

10. When it reads, it spawns four background jobs — `git_status`,
    `gpu_cards`, `model_state`, `engine_apart` — on the background
    executor, never on the UI thread. It bundles the answers into a
    `TitleStatus { git, gpus, model, separate }`, clears a stale
    `ModelAction::Failed`, updates the two-agent number, and stores the
    status in `view.title_status` with `cx.notify()` only when it changed.
    The bar reads the field at render time.

### The title bar

11. `ChatView::title_bar_block` (`title_bar.rs:8`) builds the whole bar as
    one `Div` from left to right:
    - the settings button (42 x 42 square; open settings it closes them,
      closed it dispatches `OpenSettings`);
    - the hide button (☰, dispatches `ToggleSidebar`) and, only with the
      sidebar closed, the "+" button (dispatches `NewSession`);
    - the brand cell with the `brand_name.svg` artwork, its width
      following the sidebar drag (clamped 103.5..144 px);
    - the two badges: "n WORKING" counts rows that run and are not the
      active one, "n NEEDS YOU" counts rows waiting for approval; a click
      opens the first such row;
    - the project cell: the folder's last part over the git text, coloured
      by its ending ("up to date", "changed", "to push");
    - the graphics cards: exactly two cards become one yin-yang cell
      (`yinyang::yinyang_cell`), any other count becomes 200 px cells with
      the used/total bar and the temperature;
    - the task cell, from `title_task()`: the end sign when the turn ended,
      else the count and the seals (or a bar when no seal size fits), the
      step text, the time column at the right edge;
    - the neon line: two gradient halves under the whole bar
      (`neon_half`).

## Important types and functions

| Name | File | Job |
|---|---|---|
| `sidebar_block` | `sidebar.rs` | Builds the whole sidebar column, the list included. |
| `build_sidebar_items` | `sidebar.rs` | The list's item model from `rows`: groups, rows, hits, toggle. |
| `sync_sidebar_list` | `sidebar.rs` | Resets or splices the `ListState` from the model; keeps scroll position. |
| `row_height_key` | `sidebar.rs` | The height-relevant facts: kind, has current item, title length. |
| `sidebar_live` | `sidebar.rs` | The live data of a running row: step text, progress, current, elapsed, own eta. |
| `sidebar_row_element` | `sidebar.rs` | One card: colours, hover, click, rename, progress bar, menu. |
| `sidebar_hit_element` | `sidebar.rs` | One "In conversations" search hit with its snippet. |
| `sidebar_archived_toggle` | `sidebar.rs` | The "Archived (n)" line at the list bottom. |
| `sidebar_search_field` | `sidebar.rs` | The search input; Esc clears it, empty field passes Esc on. |
| `pointer_inside` | `sidebar.rs` | True while the pointer is in the window; hover attaches only then. |
| `SidebarGroup` / `sidebar_group` | `sidebar/groups.rs` | The four groups and which one a day number falls into. |
| `SidebarItem` | `sidebar/groups.rs` | The list's item enum: Group, Row, HitsHeader, Hit, ArchivedToggle. |
| `RowHeightKey` / `RowKind` | `sidebar/groups.rs` | What makes a row's height: Quick / Task / Running shape. |
| `SIDEBAR_LIST_OVERDRAW` | `sidebar/groups.rs` | 40 px past the visible area, so scrolling does not pop cards in. |
| `group_header` / `hits_header` | `sidebar/groups.rs` | The 16 px bold headings. |
| `RunningLive` | `sidebar/rows.rs` | The running row's live data bundle. |
| `RowTooltip` / `row_tooltip_lines` / `row_tooltip_card` | `sidebar/rows.rs` | The hover card: title, path, stats, change report. |
| `end_mark` | `sidebar/rows.rs` | The status glyph, colour and word of a finished session. |
| `split_label_prefix` | `sidebar/rows.rs` | Splits "Window: useful rows" into a prefix and a title. |
| `clamp_title` | `sidebar/rows.rs` | Cuts a title to at most two lines with an ellipsis. |
| `SIDEBAR_TITLE_COLUMN_OFFSET` | `sidebar/rows.rs` | 64 px: the title column is sidebar width less this. |
| `task_row_children` / `running_row_children` / `quick_row_children` | `sidebar/rows.rs` | The three row kinds' content. |
| `title_bar_block` | `title_bar.rs` | Builds the whole title bar. |
| `neon_half` | `title_bar.rs` | One gradient half of the bottom neon line. |
| `TitleStatus` | `title_status.rs` | One refresh: git text, GPU cards, model state, separate flag. |
| `GpuCard` | `title_status.rs` | One card: used/total MiB and temperature. |
| `ModelState` | `title_status.rs` | Off, NotAnswering, or Up with model and engine name. |
| `should_read` | `title_status.rs` | The read decision of the refresh loop. |
| `git_status` | `title_status.rs` | `git status --porcelain=v2 --branch` shaped as title text. |
| `gpu_cards` | `title_status.rs` | `nvidia-smi` parsed into `GpuCard`s; empty on any error. |
| `model_state` | `title_status.rs` | A plain TCP `GET /v1/models` at 127.0.0.1:8094. |
| `engine_apart` | `title_status.rs` | True when port 8095 accepts: the tensor-mode engine runs one card each. |
| `dechunk` / `parse_models` | `title_status.rs` | Decodes a chunked reply and reads model and engine from it. |
| `api_key` | `title_status.rs` | The server key, from `~/.config/llama/api_key`. |
| `yinyang_cell` | `yinyang.rs` | The taijitu of two cards: the halves are the two cards. |
| `advance_angle` | `yinyang.rs` | Turns the symbol's angle while a turn runs. |
| `ring_fill_fraction` / `is_hot` | `yinyang.rs` | Memory fill fraction; the 80 °C hot limit. |
| `start_title_status` | `main.rs` | The 1 s loop that fills `title_status`. |
| `title_status_folder` | `main.rs` | The folder the git read covers: active chat, row cwd, else app cwd. |
| `title_task` / `session_eta_text` | `strip/title_task.rs` | The task cell's data; a session's time-left text. |

## A real example, start to end

A window with three sessions: one running, one finished today with changed
files, one older.

1. The server pushes the sessions; `ChatView::rows` holds three
   `SessionRow`s (`main.rs:400`), newest first: the running one, the
   changed one (updated today), the old one (updated 10 days ago).
2. A frame runs. `sidebar_block` computes `today`, builds the eta table for
   the one running id.
3. `build_sidebar_items` walks the rows:
   - the running row: group Today, key `Running`;
   - the changed row: group Today, key `Task` (files changed is present);
   - the old row: group Older (day below today − 7), key `Quick`.
   The model is `[Group(Today), Row{0}, Row{1}, Group(Older), Row{2}]`.
4. `sync_sidebar_list` sees the first-to-last difference from the empty old
   list and splices all five in.
5. The visible rows draw: row 0 gets the lit card with `▶`, "RUNNING STEP
   2/5 · 1m · 20–40m left", the progress bar under it; row 1 gets the
   normal task card, "✓" mark, title, "window · folder · 36m · +3060 −345",
   clock at the right; row 2 gets one muted line, label and clock.
6. Hovering row 1 opens the tooltip card: title, path with "~", "2 turns ·
   36m · finished 17:47", "19 files · +2328 −662" in green and red.
7. Meanwhile the status loop read: git says "main · 3 changed" (amber),
   `nvidia-smi` gave two cards, port 8095 refused — `separate` false.
   `title_status` is stored; the bar draws the project cell with the amber
   git line and one yin-yang cell, the two halves sharing the cards'
   memory, the symbol turning while the turn runs (`yinyang_angle`,
   advanced with `advance_angle`).
8. The task cell reads `title_task()`: the running session's count, the
   seals at the largest size that fits, the step text under them.

## The decisions behind it

- **The list is virtualized** (the 2026-12-26 task): a frame pays for a
  dozen cards, not for every session; the item model drives the splice.
- **The splice keeps the scroll anchor** (`sync_sidebar_list`'s comment):
  proportional below the changed range, at its start inside, so a reorder
  refresh keeps the position.
- **Hover attaches only while the pointer is inside the window**
  (`pointer_inside`): GPUI keeps the last pointer position, so without the
  check the tooltip card would come back after the pointer leaves.
- **The eta table is built before the row loop** (correction 1b): the
  estimate needs `&mut self` (it writes the session's freeze), the loop
  borrows `self.rows`; and each running row shows its own session's
  estimate, not the active one's.
- **The badges count only the other sessions**: the active one is on
  screen, so the sidebar's own view of it is the one that matters
  (`title_bar.rs` comment).
- **Exactly two cards become one yin-yang cell** (Juan 2026-12-28): 400 px,
  the same total width as the two cells it replaces, so the width sums do
  not change; `separate` (port 8095) tells when the halves move apart.
- **The git read must not lock the index**: `GIT_OPTIONAL_LOCKS=0`, so a
  concurrent git in the folder stays fast (`title_status.rs` comment).
- **The api key never leaves the request**: it only goes into the
  `Authorization` header, never into a log, an error text or a command
  line (`api_key`'s comment).
- **The yin-yang reads happen in the background, never on the UI thread**
  (`engine_apart`'s comment).

## What can go wrong

- **A missing wallpaper photo**: `img(sidebar_photo)` carries
  `with_fallback(|| div())`, so the sidebar falls back to the wash alone
  (the layout test covers it). The same fallback guards every artwork in
  the bar: the brand sign, the seals, the end sign, the brand name.
- **`nvidia-smi` fails, is missing or the line does not parse**: `gpu_cards`
  returns an empty list; the bar draws no GPU cells.
- **The git command fails or the folder is not a repo**: `git_status`
  returns `None`; the git line hides, the folder name stands alone.
- **The model server is down**: the connect fails within 500 ms →
  `ModelState::Off`. A live connection that writes or answers badly →
  `NotAnswering`. A slow read: whatever arrived by the 2 s limit stays and
  goes through `parse_models`.
- **A chunked reply splits the JSON**: `dechunk` rebuilds the body from
  the chunk framing first, so the braces hold; a malformed chunk ends the
  decode there and what decoded before stays.
- **A row's index goes stale**: the item model carries the index in
  `rows`; the render closure checks `view.rows.get(*ix)` and draws an empty
  div when the row is gone, because the model is rebuilt every frame before
  the list lays out.
- **A row changes shape off screen**: the height key carries shape, current
  item and title length, so the change splices the list and the row is
  measured again — otherwise its cached height would clip it.
- **The sidebar is dragged**: the width change remeasures the list and the
  brand cell width follows the drag, clamped to its limits.