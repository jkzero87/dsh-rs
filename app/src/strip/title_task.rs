//! The title bar's task: the TitleTask struct, the STEP line counter and the ChatView methods that build them.
use super::*;

/// Window task: the title bar's time and step data — the old TIME cell's
/// values moved out of the bottom dock, plus the step counter.
pub(crate) struct TitleTask {
    /// The step counter: the todo list's count, or the running turn's
    /// "STEP n/m" line; `None` when neither exists.
    pub counter: Option<state::StepCount>,
    /// The counter's item text, with the "STEP n/m" prefix removed.
    pub item_text: Option<String>,
    /// The time's main value: the elapsed label running, the worked time
    /// idle, or "WAITING FOR YOU" / "COMPACTING" in amber.
    pub time_value: String,
    /// The time's detail: the estimate running, "finished 14:24" idle.
    pub time_detail: String,
    /// The value's colour: amber when waiting or compacting, else the ink.
    pub time_color: Hsla,
    /// The background jobs ("2 jobs running") while there are any.
    pub jobs_text: Option<String>,
    /// The fighting-game sign of how the last turn ended: the asset's file
    /// name and the sign's width in px at 26 px of height — the sign is
    /// scaled up to fill the title bar, keeping this aspect. `Some` only
    /// when the turn is not running, not waiting and not compacting, from
    /// the active row's `last_end` — the same field the sidebar's
    /// `end_mark` reads.
    pub end_sign: Option<(&'static str, f32)>,
}

/// The running turn's "STEP <n>/<m>" counter, from the first line of an
/// assistant text: 1 <= n <= m <= 20. `None` when the line does not carry
/// one.
fn step_line_counter(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("STEP")?.trim_start();
    let digits_end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if digits_end == 0 {
        return None;
    }
    let n: usize = rest[..digits_end].parse().ok()?;
    let after = &rest[digits_end..];
    let after_slash = after.strip_prefix('/')?;
    let total_end = after_slash
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after_slash.len());
    if total_end == 0 {
        return None;
    }
    let m: usize = after_slash[..total_end].parse().ok()?;
    if !(1..=20).contains(&n) || !(1..=20).contains(&m) || n > m {
        return None;
    }
    Some((n, m))
}

impl ChatView {
    /// Window task: the title bar's time and step data. `None` when the
    /// session has no messages. The step counter is the todo list's
    /// `step_count` when there is one; otherwise, while the turn runs, the
    /// last assistant text after the last user message whose first line
    /// starts with "STEP <n>/<m>" (1 <= n <= m <= 20) — the same progress
    /// (n - 0.5) / m feeds the time estimate. The model step number is
    /// gone; the background jobs count stays while it is above 0.
    pub(crate) fn title_task(&mut self) -> Option<TitleTask> {
        if self.active_items().is_empty() {
            return None;
        }
        let (running, waiting, compacting, jobs, todo_count, step_line) = {
            let chat = self.active_chat();
            let todo_count = chat.and_then(|chat| {
                let todos = chat.state.todos.as_deref()?;
                step_count(todos, chat.state.todos_stale)
            });
            let step_line = if todo_count.is_none()
                && chat.is_some_and(|chat| chat.running)
            {
                chat.and_then(|chat| {
                    let items = &chat.state.items;
                    let last_user =
                        items.iter().rposition(|item| item.kind == ItemKind::User)?;
                    items[last_user + 1..]
                        .iter()
                        .rev()
                        .filter(|item| item.kind == ItemKind::AssistantText)
                        .find_map(|item| {
                            let line = item.text.lines().next()?;
                            step_line_counter(line).map(|(n, m)| (n, m, line.to_string()))
                        })
                })
            } else {
                None
            };
            (
                chat.is_some_and(|chat| chat.running),
                chat.is_some_and(|chat| chat.state.waiting_for_approval()),
                chat.is_some_and(|chat| matches!(chat.state.status, Status::Compacting)),
                chat.map(|chat| chat.state.running_jobs).unwrap_or(0),
                todo_count,
                step_line,
            )
        };
        // ASK task (Juan 2026-12-23): the session on screen waits for an
        // answer when the last assistant text after the last user message
        // ends with an ASK block and no turn runs.
        let ask_waiting = self.active_chat().is_some_and(|chat| {
            if chat.running {
                return false;
            }
            let items = &chat.state.items;
            let Some(last_user) = items
                .iter()
                .rposition(|item| item.kind == ItemKind::User)
            else {
                return false;
            };
            let Some(last_assistant) = items[last_user + 1..]
                .iter()
                .rev()
                .find(|item| item.kind == ItemKind::AssistantText)
            else {
                return false;
            };
            ask::split_ask(&last_assistant.text).is_some()
        });
        let counter = match todo_count {
            Some(count) => Some(count),
            None => step_line.map(|(n, m, line)| state::StepCount {
                word: "STEP",
                completed: n - 1,
                running: 1,
                total: m,
                current: n,
                current_content: Some(line),
                progress: (n as f64 - 0.5) / m as f64,
                half: Some(n - 1),
            }),
        };
        let item_text = counter.as_ref().and_then(|count| {
            count
                .current_content
                .as_deref()
                .map(strip_step_prefix)
        });
        // The estimate carries the same progress as the counter.
        let eta = self.active.clone().and_then(|id| {
            let progress = counter.as_ref().map_or(0.0, |count| count.progress);
            self.session_eta_text_with(&id, progress, counter.is_some())
        });
        let elapsed = if running {
            elapsed_label(self.active_started())
        } else {
            None
        };
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let tz_offset = local_utc_offset_secs();
        let today = local_day_number(now_ms, tz_offset);
        // The end sign: the file name and width of the fighting-game sign
        // for how the last turn ended, from the row's `last_end` — the same
        // field the sidebar's `end_mark` reads. It is `Some` only when the
        // turn is not running, not waiting and not compacting.
        let (worked, finished, end_sign) = self
            .active
            .as_deref()
            .and_then(|id| self.rows.iter().find(|row| row.id == id))
            .map(|row| {
                let worked = (row.turns > 0).then(|| idle_worked_label(row.worked_ms));
                let end = match row.last_end.as_str() {
                    "completed" => Some(("end_finished.svg", 150.4)),
                    "error" => Some(("end_ko.svg", 93.6)),
                    "aborted" | "max-tokens" | "step-limit" | "open" => {
                        Some(("end_stopped.svg", 102.2))
                    }
                    _ => None,
                };
                let end_sign = if running || waiting || compacting || ask_waiting {
                    None
                } else {
                    end
                };
                (worked, Some(clock_label(row.updated, tz_offset, today)), end_sign)
            })
            .unwrap_or((None, None, None));
        let (time_value, time_detail) = if waiting || ask_waiting {
            ("WAITING FOR YOU".to_string(), String::new())
        } else if compacting {
            ("COMPACTING".to_string(), String::new())
        } else if running {
            (
                elapsed.unwrap_or_else(|| "—".to_string()),
                eta.unwrap_or_default(),
            )
        } else {
            (
                worked.unwrap_or_else(|| "—".to_string()),
                match finished {
                    // The sign replaces the word "finished".
                    Some(finished) if end_sign.is_some() => finished,
                    Some(finished) => format!("finished {finished}"),
                    None => String::new(),
                },
            )
        };
        let time_color = if waiting || compacting || ask_waiting {
            theme::nn_amber()
        } else {
            theme::nn_ink()
        };
        let jobs_text = (jobs > 0).then(|| {
            if jobs == 1 {
                "1 job running".to_string()
            } else {
                format!("{jobs} jobs running")
            }
        });
        Some(TitleTask {
            counter,
            item_text,
            time_value,
            time_detail,
            time_color,
            jobs_text,
            end_sign,
        })
    }

    /// Status strip task STEP 2/3, correction 1b: the time-estimate text of
    /// ONE session. While that session's turn waits for approval the text
    /// freezes: the wait is not work, so the estimate must not drift while
    /// nobody answers — the last text computed before the wait is the
    /// estimate until the turn runs again. The freeze lives per session
    /// (`SessionChat::eta_frozen`), so the strip reads the active session's
    /// text and every running sidebar row reads its own. `None` when the
    /// rule says show nothing or the session is unknown.
    pub(crate) fn session_eta_text(&mut self, session_id: &str) -> Option<String> {
        let chat = self.sessions.get_mut(session_id)?;
        let waiting = chat.state.waiting_for_approval();
        // The estimate's inputs, read before the borrow ends so the freeze
        // can be written: the turn's elapsed minutes, the STEP 1 progress,
        // whether a task list exists and the running prompt's length.
        let (elapsed_min, progress, has_task_list, prompt_chars) = {
            let elapsed_min = chat
                .started
                .map(|started| started.elapsed().as_secs_f64() / 60.0)
                .unwrap_or(0.0);
            let count = chat
                .state
                .todos
                .as_deref()
                .and_then(|todos| step_count(todos, chat.state.todos_stale));
            let prompt_chars = chat
                .state
                .items
                .iter()
                .rev()
                .find(|item| item.kind == ItemKind::User)
                .map_or(0, |item| item.text.chars().count());
            (
                elapsed_min,
                count.as_ref().map_or(0.0, |count| count.progress),
                count.is_some(),
                prompt_chars,
            )
        };
        if waiting {
            return chat.eta_frozen.clone();
        }
        let text = eta::estimate_text(
            &self.task_minutes,
            elapsed_min,
            progress,
            has_task_list,
            prompt_chars,
        );
        if text.is_some() {
            chat.eta_frozen = text.clone();
        }
        text
    }

    /// Window task: the same estimate as [`Self::session_eta_text`], but
    /// the progress and the task-list flag come from the caller — the title
    /// bar's counter may be a "STEP n/m" line rather than a todo list.
    fn session_eta_text_with(
        &mut self,
        session_id: &str,
        progress: f64,
        has_task_list: bool,
    ) -> Option<String> {
        let chat = self.sessions.get_mut(session_id)?;
        let waiting = chat.state.waiting_for_approval();
        let elapsed_min = chat
            .started
            .map(|started| started.elapsed().as_secs_f64() / 60.0)
            .unwrap_or(0.0);
        let prompt_chars = chat
            .state
            .items
            .iter()
            .rev()
            .find(|item| item.kind == ItemKind::User)
            .map_or(0, |item| item.text.chars().count());
        if waiting {
            return chat.eta_frozen.clone();
        }
        let text = eta::estimate_text(
            &self.task_minutes,
            elapsed_min,
            progress,
            has_task_list,
            prompt_chars,
        );
        if text.is_some() {
            chat.eta_frozen = text.clone();
        }
        text
    }
}
